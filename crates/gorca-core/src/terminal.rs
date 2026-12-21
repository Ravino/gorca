// SPDX-License-Identifier: GPL-3.0-or-later
//! The terminal arm of the Reader (milestone M6, ADR-0001 T-2, ADR-0008 tier W3).
//!
//! The policy lives in the `ext-vte` extension (prompt detection, new output against repaint,
//! typed-character suppression, history reading, password prompts); this module is its host.
//! It owns what the extension must not: the clock, the screen reads (`TextOp::Screen`, run by
//! the runtime under a deadline), the speech (verbalised, stamped with an epoch) and the keys.
//! The extension is reached only through the [`TermSession`] seam: the extension host's slot
//! (the WASM component, `AppExt::terminal`) or the native build the daemon linked in
//! ([`crate::TermProvider`]). The core imports no extension crate.
//!
//! The core never asks what application a terminal is: a node with role `Terminal` is one
//! (WE-1) and the manifest of the extension decides whose terminals it serves. Keys go to the
//! extension unclassified ([`RawKey`]): which key is a readline motion is shell policy. Quirks
//! of one terminal widget live in connector data (`Toolkit::text_unit`, the `Screen` query that
//! avoids VTE's unreliable character count).

use gorca_i18n::{MsgId as M, t};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_ext_api::terminal::{
    Ms, RawKey, TermAction, TermConfig, TermCounters, TermEdit, TermInput, TermSnapshot, Unit,
    Urgency,
};
use gorca_input_api::{KeyEvent, KeyIntent, Modifiers, static_keycode};
use gorca_model::sem::SemRole;
use gorca_model::{Epoch, NodeKey, NodeSnapshot, Prio, TextDelta, Utterance};

use crate::nodekind::role_of;
use gorca_rt::BudgetClass;
use gorca_speech::How;

use crate::SpeechIntent;
use crate::present::message;
use crate::reader::{Reader, ReaderEffect, ReaderEffects};
use crate::text::caret::Reply;
use crate::text::{TextOp, TextReqId};
use crate::{TermSession, TermStep};

/// The shortest time between two on-demand re-trackings of one terminal.
const RETRACK_INTERVAL: Duration = Duration::from_millis(500);

/// The Reader's terminal state: at most one tracked terminal, the focused one.
#[derive(Debug, Default)]
pub struct TermState {
    tracked: Option<Tracked>,
    /// Counters of terminals that were tracked before (added to the live one's on read).
    retired: TermCounters,
    /// Screen reads started, answered and lost, for the e2e gates.
    pub reads: TermReads,
    /// Fail closed (VP): a secret prompt was seen, by the extension or by the core's own keyword
    /// check of the screen it read, and no Enter or cancel has ended it. While it holds, everything
    /// spoken for the terminal is marked sensitive, and a typed key the extension did not answer
    /// (fault, busy, disabled) is claimed and spoken by the core, marked sensitive.
    secret_hold: bool,
    /// Numbers the trackings: a screen generation is only comparable within one tracking.
    next_serial: u64,
    /// The last on-demand re-tracking on a key (see `Reader::focus_audit_on_key`).
    retrack_at: Option<(NodeKey, Instant)>,
    /// The re-reads of the focus state of a tracked terminal whose application has not earned the
    /// protection (see `Reader::term_protection_watch`).
    protect: Option<ProtectWatch>,
}

/// The backoff of the focus-state re-reads of an unprotected tracked terminal: its first
/// attempt, and the longest wait between two.
const PROTECT_FIRST: Duration = Duration::from_millis(150);
const PROTECT_MAX: Duration = Duration::from_secs(2);

/// The backoff of the retries of an input the terminal policy deferred (its slot was busy):
/// first wait and ceiling. The policy keeps the input; a retry sends a tick that delivers it.
const RETRY_FIRST: u64 = 5;
const RETRY_MAX: u64 = 100;

/// The next focus-state re-read of the tracked terminal `node`, due at `due`.
#[derive(Copy, Clone, Debug)]
struct ProtectWatch {
    node: NodeKey,
    attempts: u32,
    due: Instant,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TermReads {
    pub started: u64,
    pub answered: u64,
    pub failed: u64,
    /// Events the app actor could not queue for us (the screen is then read again).
    pub events_lost: u64,
    /// Review steps that waited for a fresh screen read (events lost, focus not protected, or the
    /// terminal not tracked).
    pub review_syncs: u64,
    /// Trackings restarted by a key press in the focused terminal that had lost its tracking.
    pub retracked_on_key: u64,
    /// Focus-state re-reads started by the timer for a tracked terminal that was unprotected.
    pub protection_reads: u64,
}

/// A key whose step the policy deferred (its slot was busy), kept by the Reader so the
/// post-policy rules (echo settings, secret hold, fail-closed echo, generic echo) still see it
/// when the retry finally resolves.
#[derive(Copy, Clone, Debug)]
struct DeferredKey {
    key: RawKey,
    epoch: Epoch,
}

/// Secret-line state carried across terminal screen snapshots (ADR-0002 X-11, S4): the visible
/// rows are classified from the top of the stream, not from the top of the screen, so a prompt
/// or PEM header that scrolled off still marks the continuation rows. Alignment is by content;
/// an unknown prefix fails closed (forced secret window).
#[derive(Clone, Debug, Default)]
pub(crate) struct TermSecretTracker {
    rows: Vec<String>,
    secret: Vec<bool>,
    /// Filter state before each row of `rows`.
    before: Vec<crate::find::SecretLines>,
    /// Filter state after the last row.
    tail: crate::find::SecretLines,
}

impl TermSecretTracker {
    fn screen_rows(text: &str) -> Vec<String> {
        let rows = gorca_ext_api::terminal::Rows::new(text);
        (0..rows.line_count())
            .map(|i| rows.line(i).trim_end().to_owned())
            .collect()
    }

    /// Longest common contiguous run of rows: `(old_start, new_start, len)`. Ties prefer a run
    /// reaching the old end and starting at the new top (the normal scroll direction).
    fn align(old: &[String], new: &[String]) -> Option<(usize, usize, usize)> {
        if old.is_empty() || new.is_empty() {
            return None;
        }
        if old.len().saturating_mul(new.len()) > 4_000_000 {
            let max = old.len().min(new.len());
            for k in (1..=max).rev() {
                if old[old.len() - k..] == new[..k] {
                    return Some((old.len() - k, 0, k));
                }
            }
            return None;
        }
        let mut prev = vec![0u32; new.len() + 1];
        let mut cur = vec![0u32; new.len() + 1];
        let mut best: Option<(usize, bool, bool, usize, usize)> = None;
        for i in 1..=old.len() {
            cur[0] = 0;
            for j in 1..=new.len() {
                if old[i - 1] == new[j - 1] {
                    let v = prev[j - 1] + 1;
                    cur[j] = v;
                    let len = v as usize;
                    let cand = (len, i == old.len(), j == len, i - len, j - len);
                    if best.is_none_or(|b| (cand.0, cand.1, cand.2) > (b.0, b.1, b.2)) {
                        best = Some(cand);
                    }
                } else {
                    cur[j] = 0;
                }
            }
            std::mem::swap(&mut prev, &mut cur);
        }
        best.map(|(len, _, _, os, ns)| (os, ns, len))
    }

    /// Classify `rows` from `state`, recording each row's prior state.
    fn classify(
        mut state: crate::find::SecretLines,
        rows: &[String],
        secret: &mut Vec<bool>,
        before: &mut Vec<crate::find::SecretLines>,
    ) -> crate::find::SecretLines {
        for row in rows {
            before.push(state.clone());
            secret.push(state.is_secret(row));
        }
        state
    }

    /// Observe a screen text and return one secret flag per visible row.
    pub(crate) fn observe(&mut self, text: &str) -> Vec<bool> {
        let new_rows = Self::screen_rows(text);
        if new_rows.is_empty() {
            *self = Self::default();
            return Vec::new();
        }
        let aligned = Self::align(&self.rows, &new_rows);
        let (secret, before, tail) = match aligned {
            Some((os, 0, len)) if !self.rows.is_empty() && len > 0 => {
                let mut secret = Vec::with_capacity(new_rows.len());
                let mut before = Vec::with_capacity(new_rows.len());
                secret.extend_from_slice(&self.secret[os..os + len]);
                before.extend(self.before[os..os + len].iter().cloned());
                let state = if os + len < self.rows.len() {
                    self.before[os + len].clone()
                } else {
                    self.tail.clone()
                };
                let tail = Self::classify(state, &new_rows[len..], &mut secret, &mut before);
                (secret, before, tail)
            }
            None => {
                let mut secret = Vec::with_capacity(new_rows.len());
                let mut before = Vec::with_capacity(new_rows.len());
                let mut state = crate::find::SecretLines::default();
                if !self.rows.is_empty() && self.tail.is_pending() {
                    state.force_secret_prefix();
                }
                let tail = Self::classify(state, &new_rows, &mut secret, &mut before);
                (secret, before, tail)
            }
            Some((os, ns, len)) => {
                // Rows appeared above the matched run (scroll up, a prepended screen or a resize
                // reflow). Routine scrolling must not re-arm the fail-closed window: the new
                // prefix rows are classified fresh, the matched run keeps its known flags and
                // the rows after it continue from the old state after the run.
                let mut secret = Vec::with_capacity(new_rows.len());
                let mut before = Vec::with_capacity(new_rows.len());
                let prefix_state = crate::find::SecretLines::default();
                let _ = Self::classify(prefix_state, &new_rows[..ns], &mut secret, &mut before);
                secret.extend_from_slice(&self.secret[os..os + len]);
                before.extend(self.before[os..os + len].iter().cloned());
                let state = if os + len < self.rows.len() {
                    self.before[os + len].clone()
                } else {
                    self.tail.clone()
                };
                let tail = Self::classify(state, &new_rows[ns + len..], &mut secret, &mut before);
                (secret, before, tail)
            }
        };
        debug_assert_eq!(secret.len(), new_rows.len());
        debug_assert_eq!(before.len(), new_rows.len());
        let mask = secret.clone();
        self.rows = new_rows;
        self.secret = secret;
        self.before = before;
        self.tail = tail;
        mask
    }
}

#[derive(Debug)]
struct Tracked {
    node: NodeKey,
    /// Which tracking this is (every `term_track` makes a new session whose generation counts
    /// from its own origin).
    serial: u64,
    sess: Box<dyn TermSession>,
    /// The screen read in flight.
    fetch: Option<TextReqId>,
    /// The epoch of the last key that reached the terminal: speech it causes carries it.
    key_epoch: Epoch,
    /// A screen read of this tracking was answered / the last one failed. A tracking with no
    /// answered read, whose last read failed and that has none in flight, has no baseline: the
    /// policy's own retries gave up or are still waiting, and a key re-reads at once.
    read_ok: bool,
    read_failed: bool,
    /// The deadlines (`ArmTimer`, in the extension's milliseconds) this tracking armed and that
    /// have not fired. A tick belongs to a session only when one of them is due: the deadlines of
    /// a session that was replaced keep firing in the runtime and must not tick (and re-arm) its
    /// successor, or every re-tracking would start another chain of timers.
    due: Vec<Ms>,
    /// The next retry of an input the policy deferred (due in the extension's milliseconds, and
    /// the attempts so far): a busy slot keeps the input and needs a wake-up to deliver it.
    retry: Option<(Ms, u32)>,
    /// Raw keys deferred with the policy's queued batch, in arrival order.
    deferred: VecDeque<DeferredKey>,
    /// The focus input was deferred; when it resolves, a session that is now down or a stand-in
    /// still needs the core's own fallback screen read.
    focus_deferred: bool,
    /// X-11 lookback state carried across this tracking's screen snapshots.
    secrets: TermSecretTracker,
}

fn add(a: TermCounters, b: TermCounters) -> TermCounters {
    TermCounters {
        fetches: a.fetches + b.fetches,
        fetch_failed: a.fetch_failed + b.fetch_failed,
        settled_local: a.settled_local + b.settled_local,
        resync_mismatch: a.resync_mismatch + b.resync_mismatch,
        output_spoken: a.output_spoken + b.output_spoken,
        output_lines_spoken: a.output_lines_spoken + b.output_lines_spoken,
        output_lines_skipped: a.output_lines_skipped + b.output_lines_skipped,
        repaints: a.repaints + b.repaints,
        typed_echoed: a.typed_echoed + b.typed_echoed,
        typed_explained: a.typed_explained + b.typed_explained,
        history_read: a.history_read + b.history_read,
        secret_prompts: a.secret_prompts + b.secret_prompts,
    }
}

/// The key as the extension sees it: keysym, typed scalar, modifiers (locks removed) and the
/// lowercase letter of the physical key, so the Control and Alt shortcuts work in every layout
/// (as `gorca_input_api::classify_text_key` does). No shell knowledge lives here.
pub fn raw_key(ev: &KeyEvent) -> RawKey {
    let m = ev.modifiers.without_locks();
    let phys = (b'a'..=b'z')
        .find(|c| {
            let name = [*c];
            std::str::from_utf8(&name)
                .ok()
                .and_then(static_keycode)
                .is_some_and(|code| code == ev.keycode)
        })
        .unwrap_or(0);
    RawKey {
        keysym: ev.keysym,
        unichar: ev.unichar,
        phys,
        shift: m.contains(Modifiers::SHIFT),
        ctrl: m.contains(Modifiers::CONTROL),
        alt: m.contains(Modifiers::MOD1),
        logo: m.intersects(Modifiers::MOD4),
    }
}

/// The modifiers of a raw key as the generic key echo sees them (locks were already removed).
fn raw_modifiers(k: &RawKey) -> Modifiers {
    let mut m = Modifiers::empty();
    if k.shift {
        m |= Modifiers::SHIFT;
    }
    if k.ctrl {
        m |= Modifiers::CONTROL;
    }
    if k.alt {
        m |= Modifiers::MOD1;
    }
    if k.logo {
        m |= Modifiers::MOD4;
    }
    m
}

/// The terminal session of last resort: no policy, so it says nothing and claims nothing, but it
/// keeps reading the screen (on focus and, rate limited, after changes) so that the core's own
/// secret-prompt check (`TermState::secret_hold`) still sees a password prompt.
#[derive(Debug, Default)]
struct WatchOnly {
    armed: bool,
}

impl TermSession for WatchOnly {
    fn step(&mut self, now: Ms, input: TermInput, out: &mut Vec<TermAction>) -> TermStep {
        match input {
            TermInput::Focus => out.push(TermAction::FetchScreen),
            TermInput::Edit(_) | TermInput::Caret(_) if !self.armed => {
                self.armed = true;
                out.push(TermAction::ArmTimer(now + 150));
            }
            TermInput::Tick if self.armed => {
                self.armed = false;
                out.push(TermAction::FetchScreen);
            }
            TermInput::Key(_)
            | TermInput::Raw(_)
            | TermInput::Edit(_)
            | TermInput::Caret(_)
            | TermInput::Screen { .. }
            | TermInput::ScreenFailed
            | TermInput::Tick
            | TermInput::Blur => {}
        }
        TermStep::Done
    }
    fn counters(&self) -> TermCounters {
        TermCounters::default()
    }
    fn snapshot(&self) -> Option<TermSnapshot> {
        None
    }
    fn degraded(&self) -> bool {
        true
    }
}

/// Words of a password prompt, matched as substrings of the lowercased line (the core's own
/// fail-closed table: broader than the extension's expression, it only ever over-marks).
const SECRET_SUBSTR: &[&str] = &[
    "pass",
    "secret",
    "token",
    "credential",
    "verification code",
    "contrase\u{f1}a",
    "senha",
    "\u{43f}\u{430}\u{440}\u{43e}\u{43b}",
    "\u{441}\u{435}\u{43a}\u{440}\u{435}\u{442}",
    "\u{43a}\u{43e}\u{434}\u{43e}\u{432}\u{430}\u{44f} \u{444}\u{440}\u{430}\u{437}\u{430}",
    "\u{43a}\u{43e}\u{434} \u{43f}\u{43e}\u{434}\u{442}\u{432}\u{435}\u{440}\u{436}\u{434}\u{435}\u{43d}\u{438}\u{44f}",
    "\u{43f}\u{438}\u{43d}-\u{43a}\u{43e}\u{434}",
    "\u{43f}\u{438}\u{43d}\u{43a}\u{43e}\u{434}",
];

/// Does `line` read like a prompt for a secret: a keyword and a trailing colon or question mark?
pub(crate) fn is_secret_prompt(line: &str) -> bool {
    let l = line.trim_end().to_lowercase();
    if !l.ends_with([':', '?', '\u{ff1a}', '\u{ff1f}']) {
        return false;
    }
    SECRET_SUBSTR.iter().any(|w| l.contains(w))
        || l.split(|c: char| !c.is_alphanumeric())
            .any(|w| w == "pin" || w == "otp")
}

/// Is the screen row under the caret a secret prompt?
fn caret_row_is_secret_prompt(screen: &str, caret: Option<u32>) -> bool {
    let rows = gorca_ext_api::terminal::Rows::new(screen);
    let (row, _) = rows.locate(caret.unwrap_or(0));
    is_secret_prompt(rows.line(row))
}

/// A one-line description of an input for the debug log: kinds and offsets, never text. A key is
/// never named: it may be a password character.
fn input_kind(i: &TermInput) -> String {
    match i {
        TermInput::Key(_) | TermInput::Raw(_) => "key".to_owned(),
        TermInput::Edit(TermEdit::Insert { offset, len, text }) => {
            format!("insert at {offset} len {len} payload {}", text.is_some())
        }
        TermInput::Edit(TermEdit::Delete { offset, len }) => {
            format!("delete at {offset} len {len}")
        }
        TermInput::Edit(TermEdit::Replaced) => "replaced".to_owned(),
        TermInput::Caret(o) => format!("caret {o}"),
        TermInput::Screen { text, caret } => {
            format!("screen {} chars caret {caret:?}", text.chars().count())
        }
        TermInput::ScreenFailed => "screen failed".to_owned(),
        TermInput::Tick => "tick".to_owned(),
        TermInput::Focus => "focus".to_owned(),
        TermInput::Blur => "blur".to_owned(),
    }
}

impl Reader {
    /// Is a terminal the tracked text object?
    pub(crate) fn term_tracked(&self) -> bool {
        self.text.term.tracked.is_some()
    }

    /// Test probe: how many trackings have been started.
    #[cfg(test)]
    pub(crate) fn term_trackings(&self) -> u64 {
        self.text.term.next_serial
    }

    pub(crate) fn term_is(&self, node: NodeKey) -> bool {
        self.text
            .term
            .tracked
            .as_ref()
            .is_some_and(|t| t.node == node)
    }

    /// The counters of every terminal tracked so far.
    pub fn terminal_counters(&self) -> TermCounters {
        let live = self
            .text
            .term
            .tracked
            .as_ref()
            .map_or_else(TermCounters::default, |t| t.sess.counters());
        add(self.text.term.retired, live)
    }

    pub fn terminal_reads(&self) -> TermReads {
        self.text.term.reads
    }

    /// The extension's current idea of the focused terminal's screen, for review.
    pub(crate) fn term_snapshot(&self, node: NodeKey) -> Option<TermSnapshot> {
        let t = self.text.term.tracked.as_ref().filter(|t| t.node == node)?;
        let mut s = t.sess.snapshot()?;
        // Unique over the whole run: a model built from an earlier tracking of the same terminal
        // (Alt+Tab away and back) must never look current because the counts happen to agree.
        s.generation = (t.serial << 32) | (s.generation & 0xffff_ffff);
        Some(s)
    }

    /// The secret flags of a terminal screen observed now, updating the lookback tracker.
    pub(crate) fn term_secret_rows(&mut self, node: NodeKey, text: &str) -> Option<Vec<bool>> {
        let t = self.text.term.tracked.as_mut().filter(|t| t.node == node)?;
        Some(t.secrets.observe(text))
    }

    /// The presented snapshot of `node` when it is the focused terminal but not tracked (its
    /// tracking was skipped or lost; review starts it on demand).
    pub(crate) fn term_untracked_focus(&self, node: NodeKey) -> Option<Arc<NodeSnapshot>> {
        let p = self.presented.as_ref()?;
        (p.node == node
            && role_of(&p.snap) == SemRole::Terminal
            && !self.term_is(node)
            && self.dir.text_window_follows(node.app))
        .then(|| Arc::clone(&p.snap))
    }

    /// Start tracking the presented terminal `snap` for review (its first screen read is under
    /// way). Review mode does not speak, so the extension's own speech is silent.
    pub(crate) fn term_adopt(&mut self, snap: &NodeSnapshot, fx: &mut ReaderEffects) {
        self.text.term.reads.review_syncs += 1;
        self.term_track(snap, fx);
    }

    /// May the held screen of `node` be missing output? True when events were lost, or when its
    /// application does not hold the protection (its text events are dropped, uncounted); the
    /// screen is then read again, and the caller waits for the answer.
    pub(crate) fn term_review_untrusted(&mut self, node: NodeKey, fx: &mut ReaderEffects) -> bool {
        if !self.term_is(node) {
            return false;
        }
        let lost = self.text_losses(fx);
        let unprotected = self
            .focused_app
            .as_ref()
            .is_some_and(|f| !f.protects(node.app));
        if unprotected && !lost {
            self.term_events_lost(fx);
        }
        if lost || unprotected {
            self.text.term.reads.review_syncs += 1;
        }
        lost || unprotected
    }

    fn term_ms(&self) -> Ms {
        u64::try_from(
            self.now
                .saturating_duration_since(self.text.origin)
                .as_millis(),
        )
        .unwrap_or(u64::MAX)
    }

    fn term_config(&self) -> TermConfig {
        let s = &self.cmd.effective.terminal;
        TermConfig {
            settle_ms: s.settle_ms,
            burst_lines: s.burst_lines,
            prompt_markers: s.prompt_markers.clone(),
            prompt_regex: s.prompt_regex.clone(),
            secret_regex: s.secret_regex.clone(),
            boundary: gorca_ext_api::terminal::BoundaryMode {
                cue: self.cmd.effective.editing.boundary.cue,
                say: self.cmd.effective.editing.boundary.say,
                repeat: self.cmd.effective.editing.boundary.repeat,
            },
            word_level: match self.cmd.effective.editing.word {
                gorca_config::WordLevel::Auto => None,
                gorca_config::WordLevel::Fine => Some(gorca_ext_api::terminal::WordLevel::Fine),
                gorca_config::WordLevel::Medium => Some(gorca_ext_api::terminal::WordLevel::Medium),
                gorca_config::WordLevel::Coarse => Some(gorca_ext_api::terminal::WordLevel::Coarse),
            },
            ..TermConfig::default()
        }
    }

    /// How coarse a word is in a terminal: the user's `[editing] word`, else the terminal
    /// extension's default (medium, `gorca_ext_api::terminal::DEFAULT_WORD_LEVEL`).
    pub(crate) fn term_word_level(&self) -> gorca_model::WordLevel {
        use gorca_ext_api::terminal::{DEFAULT_WORD_LEVEL, WordLevel as Sdk};
        let level = match self.cmd.effective.editing.word {
            gorca_config::WordLevel::Auto => DEFAULT_WORD_LEVEL,
            gorca_config::WordLevel::Fine => Sdk::Fine,
            gorca_config::WordLevel::Medium => Sdk::Medium,
            gorca_config::WordLevel::Coarse => Sdk::Coarse,
        };
        match level {
            Sdk::Fine => gorca_model::WordLevel::Fine,
            Sdk::Medium => gorca_model::WordLevel::Medium,
            Sdk::Coarse => gorca_model::WordLevel::Coarse,
        }
    }

    /// The units of terminal review.
    pub(crate) fn term_units(&self) -> crate::review::segment::TermUnits {
        crate::review::segment::TermUnits(self.term_word_level())
    }

    /// The focus presentation of a terminal finished: track it and read its screen.
    pub(crate) fn term_track(&mut self, snap: &NodeSnapshot, fx: &mut ReaderEffects) {
        self.term_untrack("retrack");
        let cfg = self.term_config();
        let sess = self.term_open_real(snap.key(), &cfg).or_else(|| {
            // An application with extensions whose terminal policy is gone (disabled after
            // repeated faults) is still watched for secret prompts, by the core alone: fail closed.
            self.ext
                .as_ref()
                .and_then(|src| src.for_app(snap.key().app))
                .map(|_| Box::new(WatchOnly::default()) as Box<dyn TermSession>)
        });
        let Some(sess) = sess else {
            return;
        };
        self.term_start(snap.key(), sess, fx);
    }

    /// The extension host's terminal policy for this application (the WASM component), else the
    /// native build the daemon installed; neither: none (a busy or disabled slot gives none).
    fn term_open_real(&self, node: NodeKey, cfg: &TermConfig) -> Option<Box<dyn TermSession>> {
        self.ext
            .as_ref()
            .and_then(|src| src.for_app(node.app))
            .and_then(|a| a.terminal(cfg))
            .or_else(|| self.term_provider.as_ref().map(|p| p.open(cfg)))
    }

    fn term_start(&mut self, node: NodeKey, sess: Box<dyn TermSession>, fx: &mut ReaderEffects) {
        self.text.term.next_serial += 1;
        tracing::debug!(target: "gorca_terminal", ?node, serial = self.text.term.next_serial, "terminal tracked");
        self.text.term.tracked = Some(Tracked {
            node,
            serial: self.text.term.next_serial,
            sess,
            fetch: None,
            key_epoch: self.epoch.current(),
            read_ok: false,
            read_failed: false,
            due: Vec::new(),
            retry: None,
            deferred: VecDeque::new(),
            focus_deferred: false,
            secrets: TermSecretTracker::default(),
        });
        self.term_step(TermInput::Focus, fx);
        // The core reads the screen itself when the policy did not ask and cannot answer (it is
        // down or a stand-in): its own secret-prompt check needs it. A live policy that merely
        // deferred the focus (a busy slot) gets it from its own retry, with no second read.
        if self
            .text
            .term
            .tracked
            .as_ref()
            .is_some_and(|t| t.fetch.is_none() && (t.sess.degraded() || !t.sess.alive()))
        {
            self.term_fetch(fx);
        }
    }

    /// A key press found the focused terminal untracked: its tracking was lost without a focus
    /// change (the first focus came before its extension attached, the policy slot was busy or
    /// down at that moment, a node-removed event, a mode that was not `Focus` when it settled).
    /// A terminal that holds the focus is tracked again, from the presented snapshot, at most
    /// once per `RETRACK_INTERVAL`. Returns true when it started. Never a guess about focus:
    /// the focus state must still be on the presented terminal.
    pub(crate) fn term_retrack_on_key(&mut self, fx: &mut ReaderEffects) -> bool {
        if !self.text_active() {
            return false;
        }
        // Tracked with a real policy: nothing to repair. Tracked by the stand-in (the policy slot
        // was busy or down at the focus): upgraded below once a real session can be opened.
        let degraded = self
            .text
            .term
            .tracked
            .as_ref()
            .is_some_and(|t| t.sess.degraded());
        // Tracked with a real policy that has no baseline: every screen read failed (the
        // application was busy) and the policy's own retries are used up or still waiting.
        let cold = self.text.term.tracked.as_ref().is_some_and(|t| {
            !degraded
                && t.read_failed
                && !t.read_ok
                && t.fetch.is_none()
                && t.sess.snapshot().is_none()
        });
        if self.term_tracked() && !degraded && !cold {
            return false;
        }
        let Some(p) = &self.presented else {
            return false;
        };
        let focused_here = matches!(
            self.focus,
            crate::focus::FocusState::Focused { node, .. } if node == p.node
        );
        if role_of(&p.snap) != SemRole::Terminal
            || !focused_here
            || self.selection_node == Some(p.node)
            || !self.dir.text_window_follows(p.node.app)
        {
            return false;
        }
        // A baseline-less terminal is not rate limited by time: its re-read is bounded by the
        // read in flight (one at a time, each with its own deadline), and the policy's own
        // backed-off retries cover the keyless case.
        if !cold
            && let Some((n, at)) = self.text.term.retrack_at
            && n == p.node
            && self.now.saturating_duration_since(at) < RETRACK_INTERVAL
        {
            return false;
        }
        let (node, snap) = (p.node, Arc::clone(&p.snap));
        if degraded || cold {
            // Only a tracking for the focused terminal itself, and only when the policy is back:
            // otherwise the stand-in stays (it keeps the secret watch) and nothing restarts.
            if !self.term_is(node) {
                return false;
            }
            let cfg = self.term_config();
            let Some(sess) = self.term_open_real(node, &cfg) else {
                return false;
            };
            self.text.term.retrack_at = Some((node, self.now));
            self.text.term.reads.retracked_on_key += 1;
            tracing::debug!(target: "gorca_terminal", ?node, cold, "terminal without its policy or baseline: tracking it again");
            // A secret prompt seen by the stand-in still holds: the new session starts from a
            // fresh read and must not speak a password prompt aloud meanwhile.
            let hold = self.text.term.secret_hold;
            self.term_untrack("upgrade");
            self.text.term.secret_hold = hold;
            self.term_start(node, sess, fx);
            return true;
        }
        tracing::debug!(target: "gorca_terminal", ?node, "focused terminal untracked at a key: tracking it again");
        self.term_track(&snap, fx);
        // Only a tracking with a real policy uses up the interval: an attempt that found none
        // (slot absent or busy) or fell back to the stand-in must not hold back the next key's,
        // the policy may be back (the stand-in is upgraded at that key).
        let started = self.term_tracked();
        let real = self
            .text
            .term
            .tracked
            .as_ref()
            .is_some_and(|t| !t.sess.degraded());
        if started && real {
            self.text.term.retrack_at = Some((node, self.now));
        }
        self.text.term.reads.retracked_on_key += 1;
        started
    }

    /// The text layer is active again (review ended, a mode that had switched it off is over)
    /// with `node` still the tracked terminal: keep its session, with what the last key made it
    /// expect, and have it read the screen again (what happened meanwhile is a plain change, not
    /// a new baseline that would speak the line over a history recall). False when the terminal
    /// is not tracked, or only by the stand-in: the caller tracks it afresh. A tracking that has
    /// no baseline yet is left alone (see below).
    pub(crate) fn term_resume(&mut self, node: NodeKey, fx: &mut ReaderEffects) -> bool {
        let Some(t) = self
            .text
            .term
            .tracked
            .as_ref()
            .filter(|t| t.node == node && !t.sess.degraded())
        else {
            return false;
        };
        // A session without a baseline has a read in flight or is retried by the policy and by
        // the next key (`term_retrack_on_key`): it is never started a second time here, which
        // would orphan the read in flight.
        if t.read_ok {
            self.term_events_lost(fx);
        }
        true
    }

    /// Focus moved on, or the terminal is gone: wipe what the extension knows (secrets included).
    pub(crate) fn term_untrack(&mut self, why: &'static str) {
        self.text.term.secret_hold = false;
        if let Some(mut t) = self.text.term.tracked.take() {
            tracing::debug!(target: "gorca_terminal", node = ?t.node, serial = t.serial, why, "terminal untracked");
            let mut sink = Vec::new();
            t.sess.step(0, TermInput::Blur, &mut sink);
            self.text.term.retired = add(self.text.term.retired, t.sess.counters());
        }
    }

    /// The tracked terminal was removed, or its application is gone.
    pub(crate) fn term_node_gone(
        &mut self,
        node: Option<NodeKey>,
        app: Option<gorca_model::AppId>,
    ) {
        let hit = self
            .text
            .term
            .tracked
            .as_ref()
            .is_some_and(|t| node == Some(t.node) || app == Some(t.node.app));
        if hit {
            self.term_untrack("node or app gone");
        }
    }

    /// A key that reaches the terminal. True when the extension speaks it itself, so the
    /// generic key echo stays silent (no double echo, TI-3).
    pub(crate) fn term_key(&mut self, intent: &KeyIntent, fx: &mut ReaderEffects) -> bool {
        if !intent.event.pressed || !self.text_active() {
            return false;
        }
        if let Some(t) = &mut self.text.term.tracked {
            t.key_epoch = intent.epoch;
            // Not a publish: the key is no proof of focus. A terminal whose application has not
            // earned the protection reads its focus state again (the earlier read failed).
            let node = t.node;
            self.reconfirm_on_key(node, fx);
        }
        self.text.stats.keys_seen += 1;
        self.term_step(TermInput::Raw(raw_key(&intent.event)), fx)
    }

    pub(crate) fn term_caret(&mut self, offset: u32, fx: &mut ReaderEffects) {
        self.term_step(TermInput::Caret(offset), fx);
    }

    /// Count the rows an edit scrolled off the top of the screen, for review's anchor (ADR-0018).
    fn term_note_scroll(&mut self, delta: &TextDelta) {
        // Only a delete at the top of the screen can be a scroll: no snapshot (a call into the
        // extension) for anything else.
        match delta {
            TextDelta::Delete { offset: 0, .. } => {}
            TextDelta::Replaced { .. } => {
                self.review.scroll.exact = false;
                return;
            }
            TextDelta::Insert { .. } | TextDelta::Delete { .. } => return,
        }
        let snap = self
            .text
            .term
            .tracked
            .as_ref()
            .map(|t| t.node)
            .and_then(|n| self.term_snapshot(n));
        let hint = &mut self.review.scroll;
        let Some(snap) = snap.filter(|s| hint.serial == s.generation >> 32) else {
            hint.exact = false;
            return;
        };
        match delta {
            TextDelta::Delete { offset: 0, len, .. } => {
                if *len as usize >= snap.text.chars().count() {
                    // The whole screen went: nothing survives to be counted.
                    hint.exact = false;
                } else {
                    let gone = snap.text.chars().take(*len as usize);
                    let rows = gone.filter(|c| *c == '\n').count();
                    hint.rows = hint
                        .rows
                        .saturating_add(u32::try_from(rows).unwrap_or(u32::MAX));
                }
            }
            TextDelta::Replaced { .. } => hint.exact = false,
            TextDelta::Insert { .. } | TextDelta::Delete { .. } => {}
        }
    }

    pub(crate) fn term_edit(&mut self, delta: TextDelta, fx: &mut ReaderEffects) {
        if matches!(self.mode, crate::mode::Mode::Review { .. }) {
            self.term_note_scroll(&delta);
        } else {
            self.review.scroll.exact = false;
        }
        let edit = match delta {
            TextDelta::Insert { offset, len, text } => TermEdit::Insert {
                offset,
                len,
                text: crate::text::decode(text.as_ref())
                    .map(|t| gorca_i18n::ext::sanitize(&t).into_owned()),
            },
            TextDelta::Delete { offset, len, .. } => TermEdit::Delete { offset, len },
            TextDelta::Replaced { .. } => TermEdit::Replaced,
        };
        self.term_step(TermInput::Edit(edit), fx);
    }

    /// Is `node` the tracked terminal with an already answered baseline read?
    pub(crate) fn term_baseline_ready(&self, node: NodeKey) -> bool {
        self.text
            .term
            .tracked
            .as_ref()
            .is_some_and(|t| t.node == node && t.read_ok)
    }

    /// Events were lost upstream: the extension must read the screen again.
    pub(crate) fn term_events_lost(&mut self, fx: &mut ReaderEffects) {
        if self.term_tracked() {
            self.review.scroll.exact = false;
            self.text.term.reads.events_lost += 1;
            self.term_step(TermInput::Edit(TermEdit::Replaced), fx);
        }
    }

    /// The answer to a screen read. False when `req` is not ours.
    pub(crate) fn term_fetched(
        &mut self,
        req: TextReqId,
        result: Result<Reply, ()>,
        fx: &mut ReaderEffects,
    ) -> bool {
        let Some(t) = &mut self.text.term.tracked else {
            return false;
        };
        if t.fetch != Some(req) {
            return false;
        }
        t.fetch = None;
        let input = match result {
            Ok(Reply::Window(w)) => {
                t.read_ok = true;
                t.read_failed = false;
                self.text.term.reads.answered += 1;
                // The core's own check, whatever the extension makes of the same screen.
                if caret_row_is_secret_prompt(&w.text, w.caret) {
                    self.text.term.secret_hold = true;
                }
                {
                    // Application text: never a message reference (ADR-0010).
                    let text = gorca_i18n::ext::sanitize(&w.text).into_owned();
                    t.secrets.observe(&text);
                    TermInput::Screen {
                        text,
                        caret: w.caret,
                    }
                }
            }
            Ok(Reply::Unit(_) | Reply::Selections(_) | Reply::Format(_) | Reply::Done)
            | Err(()) => {
                t.read_failed = true;
                self.text.term.reads.failed += 1;
                TermInput::ScreenFailed
            }
        };
        self.term_step(input, fx);
        self.review_term_replied(fx);
        true
    }

    /// Is `req` the screen read of the tracked terminal?
    pub(crate) fn term_owns_fetch(&self, req: TextReqId) -> bool {
        self.text
            .term
            .tracked
            .as_ref()
            .is_some_and(|t| t.fetch == Some(req))
    }

    /// `text.say_*`, `text.spell_*` and `info.current_line` in a terminal: the unit at the
    /// caret of the screen the extension holds (no IPC).
    pub(crate) fn term_say_unit(
        &mut self,
        say: gorca_text::caret::Say,
        spell: crate::text::caret::Spell,
        epoch: Epoch,
        fx: &mut ReaderEffects,
    ) {
        use gorca_text::caret::Say;
        let node = self.text.term.tracked.as_ref().map(|t| t.node);
        let snap = node.and_then(|n| self.term_snapshot(n));
        let (Some(snap), true) = (snap, self.text_active()) else {
            self.say(t(M::TextNotInField), fx);
            return;
        };
        let (unit, how) = match say {
            Say::Char => (Unit::Char, How::Char),
            Say::Word => (Unit::Word, How::Word),
            Say::Line | Say::Paragraph => (Unit::Line, How::Line),
        };
        let level = match self.term_word_level() {
            gorca_model::WordLevel::Fine => gorca_ext_api::terminal::WordLevel::Fine,
            gorca_model::WordLevel::Medium => gorca_ext_api::terminal::WordLevel::Medium,
            gorca_model::WordLevel::Coarse => gorca_ext_api::terminal::WordLevel::Coarse,
        };
        let text = gorca_ext_api::terminal::unit_at(&snap.text, snap.caret, unit, level)
            .unwrap_or_default();
        let notice = (unit == Unit::Line && !self.text.term.secret_hold)
            .then(|| self.indent_for_node(crate::feedback::IndentSource::Terminal, node, &text));
        let notice = notice.flatten();
        let piece = crate::text::caret::Piece {
            how: Some(how),
            text,
            spell,
        };
        let said = self.speak_pieces(&[piece]);
        let id = self.utt_id();
        let mut u = message(&said, id, epoch);
        u.prio = Prio::Interrupt;
        if let Some(n) = &notice {
            n.prepend(&mut u);
        }
        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
        if let Some(n) = notice {
            n.push_cue(fx);
        }
    }

    /// A tracked terminal always has a way to get its text events: the app actor forwards them
    /// only while the Reader has published the application as the focus owner, and a real VTE
    /// says `FOCUSED` a moment after it announces the focus (a cache-served presentation or a
    /// re-validation can also withdraw the protection). The single reconfirm read of a focus
    /// change may land before the state is true, and then nothing but a key press asked again:
    /// the terminal stayed silent after Alt+Tab until the first key. While a terminal is tracked
    /// and its application has not earned the protection, the focus state is read again on a
    /// backoff (150 ms doubling to 2 s). One read in flight, never while another timeout is
    /// charged to this focus, and only a `FOCUSED` reply earns anything (fail closed).
    pub(crate) fn term_protection_watch(&mut self, fx: &mut ReaderEffects) {
        use crate::reader::Reconfirm;
        let tracked = self.text.term.tracked.as_ref().map(|t| t.node);
        let Some(node) = tracked else {
            self.text.term.protect = None;
            return;
        };
        let presented_here = self.presented.as_ref().is_some_and(|p| p.node == node);
        if !presented_here || !self.protection_unearned(node) {
            self.text.term.protect = None;
            return;
        }
        let now = self.now;
        // A charged timeout bars every read until the next key (B-1 RR-1): wake nobody for it.
        let barred = self.timeout_charged;
        let w = match self.text.term.protect {
            Some(w) if w.node == node => w,
            _ => {
                let w = ProtectWatch {
                    node,
                    attempts: 0,
                    due: now + PROTECT_FIRST,
                };
                self.text.term.protect = Some(w);
                if !barred {
                    fx.push(ReaderEffect::ArmTimer(w.due));
                }
                return;
            }
        };
        if now < w.due {
            return;
        }
        let may_ask = matches!(self.reconfirm, Reconfirm::Idle | Reconfirm::Failed(..)) && !barred;
        if may_ask {
            self.text.term.reads.protection_reads += 1;
            self.ask_state(node, fx);
        }
        // Back off on every attempt, asked or skipped.
        let attempts = w.attempts.saturating_add(1);
        let wait = PROTECT_FIRST
            .saturating_mul(1u32.checked_shl(attempts).unwrap_or(u32::MAX))
            .min(PROTECT_MAX);
        let next = ProtectWatch {
            node,
            attempts,
            due: now + wait,
        };
        self.text.term.protect = Some(next);
        if !barred {
            fx.push(ReaderEffect::ArmTimer(next.due));
        }
    }

    /// Test probe for the state model: a tracked, presented terminal whose application has not
    /// earned the protection and that has no protection watch.
    #[cfg(test)]
    pub(crate) fn term_unwatched(&self) -> bool {
        let Some(t) = &self.text.term.tracked else {
            return false;
        };
        self.presented.as_ref().is_some_and(|p| p.node == t.node)
            && self.protection_unearned(t.node)
            && self.text.term.protect.is_none_or(|w| w.node != t.node)
    }

    /// Test probe: no timeout is charged to the focus (a charged one bars the watch's reads).
    #[cfg(test)]
    pub(crate) fn timeout_charged_probe(&self) -> bool {
        !self.timeout_charged
    }

    /// Test probe: how long the protection watch is overdue (ms) and its attempts so far.
    #[cfg(test)]
    pub(crate) fn term_watch_probe(&self) -> Option<(u64, u32)> {
        let w = self.text.term.protect?;
        let over = self.now.saturating_duration_since(w.due).as_millis();
        Some((u64::try_from(over).unwrap_or(u64::MAX), w.attempts))
    }

    #[cfg(test)]
    pub(crate) fn protection_debug(&self) -> String {
        format!(
            "protect {:?}, reconfirm {:?}, presented {}, now-ish {:?}",
            self.text.term.protect,
            self.reconfirm,
            self.presented.is_some(),
            self.focus
        )
    }

    pub(crate) fn term_timer(&mut self, fx: &mut ReaderEffects) {
        let now = self.term_ms();
        let Some(t) = &mut self.text.term.tracked else {
            return;
        };
        let before = t.due.len();
        t.due.retain(|d| *d > now);
        let tick_due = t.due.len() < before;
        let retry_due = t.retry.is_some_and(|(at, _)| at <= now);
        if tick_due || retry_due {
            self.term_step(TermInput::Tick, fx);
        }
    }

    /// One input through the extension; its actions become effects. True when it claimed a key.
    fn term_step(&mut self, input: TermInput, fx: &mut ReaderEffects) -> bool {
        let now = self.term_ms();
        let is_focus = matches!(&input, TermInput::Focus);
        let current_key = if let TermInput::Raw(k) = &input {
            Some(*k)
        } else {
            None
        };
        if tracing::enabled!(tracing::Level::DEBUG) {
            // What came in, without any text: kinds and offsets only.
            tracing::debug!(now, input = %input_kind(&input), "terminal input");
        }
        let mut acts: Vec<TermAction> = Vec::new();
        let step = {
            let Some(t) = &mut self.text.term.tracked else {
                return false;
            };
            let step = t.sess.step(now, input, &mut acts);
            if step == TermStep::Deferred {
                // The policy's slot was busy: it kept the input. Retry with a backoff until it
                // answers; the echoed key comes with the retried step, never twice. The Reader
                // remembers the key so the post-policy rules still apply when the retry lands.
                if let Some(k) = current_key {
                    t.deferred.push_back(DeferredKey {
                        key: k,
                        epoch: t.key_epoch,
                    });
                }
                if is_focus {
                    t.focus_deferred = true;
                }
                let attempt = t.retry.map_or(0, |(_, a)| a);
                let wait = RETRY_FIRST
                    .saturating_mul(1u64 << attempt.min(5))
                    .min(RETRY_MAX);
                t.retry = Some((now.saturating_add(wait), attempt.saturating_add(1)));
                fx.push(ReaderEffect::ArmTimer(
                    self.now + Duration::from_millis(wait),
                ));
                tracing::debug!(now, wait, attempt, "terminal policy busy: input deferred");
            } else {
                t.retry = None;
            }
            step
        };
        if step == TermStep::Deferred {
            // The terminal arm owns the key: the policy kept it and will speak its answer on
            // the retry, so the generic echo must stay silent (never a double echo, never an
            // unscreened echo of a possibly secret character).
            return current_key.is_some();
        }
        let (deferred, keys) = {
            let Some(t) = &mut self.text.term.tracked else {
                return false;
            };
            let deferred: Vec<DeferredKey> = t.deferred.drain(..).collect();
            let mut keys: Vec<RawKey> = deferred.iter().map(|d| d.key).collect();
            if let Some(k) = current_key {
                keys.push(k);
            }
            (deferred, keys)
        };
        self.term_hold_secret(&keys, &mut acts);
        let claims = acts
            .iter()
            .filter(|a| matches!(a, TermAction::ClaimKey))
            .count();
        let mut claimed = false;
        let speak = self.text_active();
        // `echo.typed_characters` (and its toggle) governs the character a key types here as it
        // does everywhere else; the key is still claimed so the generic echo stays silent. The
        // extension's reply to a typed key is that one spoken character, nothing else.
        let any_typed = keys.iter().any(RawKey::types_a_character);
        let silent_typed = any_typed && !self.cmd.effective.echo.typed_characters;
        if !acts.is_empty() {
            // `TermAction`'s Debug shows lengths, never text.
            tracing::debug!(actions = ?acts, speak, "terminal actions");
        }
        for a in acts {
            match a {
                TermAction::ClaimKey => claimed = true,
                TermAction::Cue => {
                    if speak {
                        self.text.stats.boundary_cues += 1;
                        fx.push(ReaderEffect::Cue(gorca_output_api::CueId::Boundary));
                    }
                }
                TermAction::Say {
                    text,
                    unit,
                    urgency,
                    sensitive,
                } => {
                    if speak && !(silent_typed && unit == Unit::Char && urgency == Urgency::Key) {
                        let was_ref = gorca_i18n::ext::is_reference(&text);
                        let text = gorca_i18n::ext::resolve(&text, gorca_i18n::language());
                        if was_ref && text.is_empty() {
                            // A reference that resolved to nothing is silent, not "blank".
                            continue;
                        }
                        let notice =
                            (unit == Unit::Line && !sensitive && !self.text.term.secret_hold)
                                .then(|| {
                                    let node = self.text.term.tracked.as_ref().map(|t| t.node);
                                    self.indent_for_node(
                                        crate::feedback::IndentSource::Terminal,
                                        node,
                                        &text,
                                    )
                                })
                                .flatten();
                        let mut u = self.term_utterance(&text, unit, urgency, sensitive);
                        if let Some(n) = &notice {
                            n.prepend(&mut u);
                        }
                        let cap = self.capital_cue(&u);
                        let notice_cue = notice.as_ref().and_then(|n| n.cue);
                        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
                        if let Some(c) =
                            crate::feedback::coalesce_cue(cap.into_iter().chain(notice_cue))
                        {
                            fx.push(ReaderEffect::Cue(c));
                        }
                    }
                }
                TermAction::FetchScreen => self.term_fetch(fx),
                TermAction::ArmTimer(ms) => {
                    if let Some(t) = &mut self.text.term.tracked
                        && !t.due.contains(&ms)
                    {
                        t.due.push(ms);
                    }
                    fx.push(ReaderEffect::ArmTimer(
                        self.text.origin + Duration::from_millis(ms),
                    ));
                }
            }
        }
        // A deferred key the policy did not claim (TermKey::Other, or a policy that died while
        // the input was queued) never met the caller's generic key echo: do it here.
        if !deferred.is_empty() {
            let unclaimed: Vec<DeferredKey> = if claims == 0 {
                deferred.clone()
            } else if claims < keys.len() {
                // A combined batch: typed keys are claimed by the extension or echoed
                // fail-closed above; the unclaimed non-typed key is the generic one.
                deferred
                    .iter()
                    .filter(|d| !d.key.types_a_character())
                    .copied()
                    .collect()
            } else {
                Vec::new()
            };
            for d in unclaimed {
                self.term_echo_deferred(d, fx);
            }
        }
        // A focus deferred to the retry resolved to a policy that is now down (or a stand-in):
        // the core's own baseline read is still needed for its secret-prompt check.
        let focus_fallback = {
            let Some(t) = &mut self.text.term.tracked else {
                return claimed;
            };
            let pending = t.focus_deferred;
            if pending {
                t.focus_deferred = false;
            }
            pending && t.fetch.is_none() && (t.sess.degraded() || !t.sess.alive())
        };
        if focus_fallback {
            self.term_fetch(fx);
        }
        claimed
    }

    /// The generic key echo for a deferred key the terminal policy did not claim: the same
    /// settings (`echo.typed_characters`, `echo.command_keys`) and utterance the generic key path
    /// would have produced when the key was first pressed.
    fn term_echo_deferred(&mut self, d: DeferredKey, fx: &mut ReaderEffects) -> bool {
        if !self.text_active() {
            return false;
        }
        let echo = &self.cmd.effective.echo;
        if !echo.typed_characters {
            return false;
        }
        let k = d.key;
        let mods = raw_modifiers(&k);
        let Some(text) = crate::present::key_echo_text(k.unichar, k.keysym, mods) else {
            return false;
        };
        if crate::present::key_echo_is_action(&text) && !echo.command_keys {
            return false;
        }
        let id = self.utt_id();
        let said = crate::present::key_echo_spoken(&text, &self.text.verbalizer, &self.char_opts());
        let mut u = crate::present::key_echo(&said, id, d.epoch);
        self.mark_capital(&mut u);
        let cue = self.capital_cue(&u);
        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
        if let Some(c) = cue {
            fx.push(ReaderEffect::Cue(c));
        }
        true
    }

    /// The fail-closed rule for secrets (see `TermState::secret_hold`), applied to what the
    /// extension answered: its own sensitive marking starts the hold, the hold marks every
    /// `Say`, a typed key it left unanswered is claimed and spoken here (marked sensitive), and
    /// Enter, Ctrl+C and Ctrl+D end the hold. Nothing here depends on the extension being alive.
    fn term_hold_secret(&mut self, keys: &[RawKey], acts: &mut Vec<TermAction>) {
        let down = !self
            .text
            .term
            .tracked
            .as_ref()
            .is_none_or(|t| t.sess.alive());
        let term = &mut self.text.term;
        if acts.iter().any(|a| {
            matches!(
                a,
                TermAction::Say {
                    sensitive: true,
                    ..
                }
            )
        }) {
            term.secret_hold = true;
        }
        // A policy that cannot answer cannot say whether this is a password: assume it is.
        if term.secret_hold || down {
            for a in acts.iter_mut() {
                if let TermAction::Say { sensitive, .. } = a {
                    *sensitive = true;
                }
            }
            let ext_answered = acts
                .iter()
                .any(|a| matches!(a, TermAction::Say { .. } | TermAction::ClaimKey));
            if !ext_answered {
                for k in keys {
                    if k.types_a_character()
                        && let Some(c) = char::from_u32(k.unichar)
                    {
                        acts.push(TermAction::ClaimKey);
                        acts.push(TermAction::Say {
                            text: c.to_string(),
                            unit: Unit::Char,
                            urgency: Urgency::Key,
                            sensitive: true,
                        });
                    }
                }
            }
        }
        for k in keys {
            const RETURN: u32 = 0xff0d;
            const KP_ENTER: u32 = 0xff8d;
            let ends = matches!(k.keysym, RETURN | KP_ENTER)
                || (k.ctrl && !k.alt && matches!(k.phys, b'c' | b'd'));
            if ends {
                term.secret_hold = false;
            }
        }
    }

    fn term_fetch(&mut self, fx: &mut ReaderEffects) {
        let epoch = self.epoch.current();
        let Some(t) = &mut self.text.term.tracked else {
            return;
        };
        self.text.next_req += 1;
        let req = TextReqId(self.text.next_req);
        t.fetch = Some(req);
        self.text.term.reads.started += 1;
        fx.push(ReaderEffect::TextFetch {
            req,
            op: TextOp::Screen { node: t.node },
            class: BudgetClass::Interactive,
            epoch,
        });
    }

    /// Is a terminal secret prompt holding (everything spoken is sensitive)?
    pub(crate) fn term_secret_held(&self) -> bool {
        self.text.term.secret_hold
    }

    fn term_utterance(
        &mut self,
        text: &str,
        unit: Unit,
        urgency: Urgency,
        sensitive: bool,
    ) -> Utterance {
        let how = match unit {
            Unit::Char => How::Char,
            Unit::Word => How::Word,
            Unit::Line => How::Line,
            Unit::Text => How::Text,
        };
        let opts = if unit == Unit::Char {
            self.char_opts()
        } else {
            self.verbalize_opts()
        };
        let said = self.text.verbalizer.unit(text, how, &opts);
        let id = self.utt_id();
        let (epoch, prio) = match urgency {
            Urgency::Key => (
                self.text
                    .term
                    .tracked
                    .as_ref()
                    .map_or_else(|| self.epoch.current(), |t| t.key_epoch),
                Prio::Interrupt,
            ),
            Urgency::Queued | Urgency::Output => (self.epoch.current(), Prio::Text),
        };
        let mut u = message(&said, id, epoch);
        u.prio = prio;
        if unit == Unit::Char {
            self.mark_capital(&mut u);
        }
        if sensitive {
            self.text.sensitive_utt = Some(id);
        }
        u
    }
}

#[cfg(test)]
pub(crate) mod tests;
