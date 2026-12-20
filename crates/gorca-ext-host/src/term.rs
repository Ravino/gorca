// SPDX-License-Identifier: GPL-3.0-or-later
//! A terminal policy session over an extension slot (the `terminal` interface, ADR-0001 T-2).
//!
//! The Reader owns one [`HostTermSession`] per tracked terminal and drives it with plain inputs.
//! Every call goes through the slot, so the slot's fault policy applies: a trap, a fuel or
//! memory overrun drops the instance and a worker builds the next one; three resets in 60 seconds
//! disable the extension for the application (one spoken notice).
//!
//! The terminal policy keeps its state inside the instance (the screen, pending keys, a password
//! prompt). A fault loses it, so the session notices a new instance (the slot's generation) or a
//! lost call and starts the next call by configuring the instance and re-baselining it with a
//! `focus` (the screen is read again). Until then the session answers no actions: the Reader's
//! keys fall through to the generic key echo, so a faulted policy degrades to the core's own
//! behaviour and never goes silent. Nothing here blocks: the slot is only `try_lock`ed.
//!
//! A busy slot is not a lost instance: a command or a rebuild holds the lock for a moment while
//! the instance keeps its state. The input is queued (a terminal that dropped an edit would stay
//! silent until the next key) and the Reader retries with a timer; the queue is delivered in
//! order before the retry input.
//!
//! Debug output and logs never contain inputs (a typed key can be a password character).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use gorca_core::{TermSession, TermStep};
use gorca_ext_api::terminal::{
    Ms, TermAction, TermConfig, TermCounters, TermEdit, TermInput, TermSnapshot,
};

use crate::instance::HookKind;
use crate::slot::{Outcome, Slot};

/// Inputs kept while a slot is busy before they collapse into one screen re-read: a command or
/// a rebuild cannot hold the lock during more than a burst, and a screen re-read recovers every
/// missed change from the baseline.
const PENDING_MAX: usize = 64;

/// Reader-side handle on one terminal of one application.
pub struct HostTermSession {
    slot: Arc<Slot>,
    cfg: TermConfig,
    /// The instance generation this session last configured and drove (0: none yet).
    seen: u64,
    /// The last call was lost (faulted, rebuilding): the instance state is unknown.
    stale: bool,
    /// Inputs the slot was too busy to take (kept in arrival order, delivered before the next
    /// input; never dropped while the instance is the same one).
    pending: VecDeque<TermInput>,
    /// `step` ran since the snapshot cache was filled.
    dirty: Cell<bool>,
    cache: RefCell<Option<TermSnapshot>>,
}

impl fmt::Debug for HostTermSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostTermSession")
            .field("ext", &self.slot.name())
            .field("seen", &self.seen)
            .field("stale", &self.stale)
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl HostTermSession {
    pub fn new(slot: Arc<Slot>, cfg: TermConfig) -> Self {
        Self {
            slot,
            cfg,
            seen: 0,
            stale: false,
            pending: VecDeque::new(),
            dirty: Cell::new(true),
            cache: RefCell::new(None),
        }
    }

    /// Put one input at the back of the queue, coalescing repeated ticks and bounding a long
    /// busy period (a flood under a command): past the bound the queue collapses to one screen
    /// re-read, which brings the whole screen up to date.
    fn queue(&mut self, input: TermInput) {
        if matches!(input, TermInput::Blur) {
            // Focus is gone: earlier edits no longer matter; the wipe is what counts.
            self.pending.clear();
            self.pending.push_back(input);
            return;
        }
        if matches!(input, TermInput::Tick) && matches!(self.pending.back(), Some(TermInput::Tick))
        {
            return;
        }
        if matches!(input, TermInput::Edit(TermEdit::Replaced))
            && matches!(
                self.pending.back(),
                Some(TermInput::Edit(TermEdit::Replaced))
            )
        {
            return;
        }
        if self.pending.len() >= PENDING_MAX {
            self.pending.clear();
            self.pending.push_back(TermInput::Edit(TermEdit::Replaced));
            return;
        }
        self.pending.push_back(input);
    }
}

impl TermSession for HostTermSession {
    fn alive(&self) -> bool {
        !self.stale
    }

    fn step(&mut self, now: Ms, input: TermInput, out: &mut Vec<TermAction>) -> TermStep {
        if matches!(input, TermInput::Blur) && self.seen == 0 && self.pending.is_empty() {
            // A session the policy never ran for has nothing to wipe.
            return TermStep::Done;
        }
        self.dirty.set(true);
        // Screen text comes from the application: it must never read as a message reference.
        let input = match input {
            TermInput::Screen { text, caret } => TermInput::Screen {
                text: gorca_i18n::ext::sanitize(&text).into_owned(),
                caret,
            },
            TermInput::Edit(TermEdit::Insert {
                offset,
                len,
                text: Some(t),
            }) => TermInput::Edit(TermEdit::Insert {
                offset,
                len,
                text: Some(gorca_i18n::ext::sanitize(&t).into_owned()),
            }),
            other => other,
        };
        self.queue(input);
        // Drain in arrival order: an input that did not run is kept, never lost while the slot
        // is merely busy.
        let batch: Vec<TermInput> = self.pending.drain(..).collect();
        let send = batch.clone();
        let slot = &self.slot;
        let cfg = &self.cfg;
        let seen = self.seen;
        let fresh = self.stale;
        let r = slot.call_outcome(HookKind::Terminal, false, move |inst| {
            let gen_now = slot.generation();
            let mut fresh = fresh || gen_now != seen;
            let mut acts = Vec::new();
            if gen_now != seen {
                inst.term_configure(cfg)?;
            }
            for input in send {
                let is_focus = matches!(input, TermInput::Focus);
                let is_blur = matches!(input, TermInput::Blur);
                // A new or doubtful instance has no baseline: read the screen first. A `focus` is
                // its own baseline; a `blur` of a doubtful instance still wipes it (it may hold a
                // secret), a fresh one has nothing to wipe.
                if fresh && gen_now != seen && is_blur {
                    // Nothing to wipe in an instance this session never drove.
                } else {
                    if fresh && !is_focus && !is_blur {
                        acts.extend(inst.term_step(now, TermInput::Focus)?);
                    }
                    acts.extend(inst.term_step(now, input)?);
                }
                fresh = false;
            }
            Ok((gen_now, acts))
        });
        match r {
            Outcome::Done((gen_now, acts)) => {
                self.seen = gen_now;
                self.stale = false;
                // An extension speaks its own messages only.
                let ns = self.slot.name();
                out.extend(acts.into_iter().map(|a| match a {
                    TermAction::Say {
                        text,
                        unit,
                        urgency,
                        sensitive,
                    } => TermAction::Say {
                        text: gorca_i18n::ext::restrict_to(&text, ns).into_owned(),
                        unit,
                        urgency,
                        sensitive,
                    },
                    other => other,
                }));
                TermStep::Done
            }
            Outcome::Busy => {
                // The instance did not run anything and still holds its state: keep the inputs
                // for the Reader's retry (a later `step` delivers them first).
                self.pending = batch.into_iter().collect();
                TermStep::Deferred
            }
            Outcome::Unavailable => {
                // Disabled or faulted: the instance state is gone; the next input re-baselines.
                // An input that ran before the fault is not replayed (the policy may have acted
                // on it already).
                self.stale = true;
                TermStep::Done
            }
        }
    }

    fn counters(&self) -> TermCounters {
        self.slot
            .call(HookKind::Terminal, false, |inst| inst.term_counters())
            .unwrap_or_default()
    }

    fn snapshot(&self) -> Option<TermSnapshot> {
        if !self.dirty.get() {
            return self.cache.borrow().clone();
        }
        // A session that has not (successfully) stepped on the current instance has no screen.
        let fresh = self.seen == self.slot.generation() && !self.stale;
        let snap = if fresh {
            self.slot
                .call(HookKind::Terminal, false, |inst| inst.term_snapshot())
                .flatten()
        } else {
            None
        };
        self.dirty.set(false);
        self.cache.borrow_mut().clone_from(&snap);
        snap
    }
}
