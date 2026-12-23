// SPDX-License-Identifier: GPL-3.0-or-later
//! The clipboard contract (ADR-0021, ADR-0034 S-1..S-7).
//!
//! The core owns one queue for every clipboard write and read: `browse.copy`, `browse.copy_as_text`,
//! `info.clipboard`, `speech.copy_last`, speech-history copy, review marks and extension
//! `clipboard.write` effects all go through it. One request is in flight at a time; a newer request
//! supersedes an older one (the older answer is ignored), every request has a deadline, and the
//! queue never grows past one pending item. Text lives in [`ClipText`], whose `Debug` never prints
//! content and which is capped at [`MAX_CLIP_BYTES`]. The core never logs, stores or indexes the
//! text of a clipboard read.
//!
//! The transport is [`ClipboardSink`]: the daemon (S-9b) implements it over the Shell helper
//! client. A sink that is not installed fails every request with [`ClipError::Unavailable`].

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_i18n::{MsgId as M, msg, t};
use gorca_rt::{BoxFuture, Deadline};

use crate::reader::{Reader, ReaderEffect, ReaderEffects};

/// Largest text gorca writes to or reads from the clipboard (UTF-8 bytes); the helper enforces the
/// same cap (ADR-0034 S-5).
pub const MAX_CLIP_BYTES: usize = 4 * 1024 * 1024;
/// Deadline of one clipboard write, measured from the moment it is dispatched.
pub const WRITE_DEADLINE: Duration = Duration::from_millis(500);
/// Deadline of one clipboard read, measured from the moment it is dispatched.
pub const READ_DEADLINE: Duration = Duration::from_millis(250);
/// A clipboard read this many Unicode scalars or shorter is spoken whole; a longer one is
/// summarised (ADR-0034 §2.10).
pub const READ_FULL_SCALARS: usize = 1024;
/// A clipboard owner change this soon after an unswallowed Ctrl+C in native selection mode belongs
/// to that copy (ADR-0021 S-3).
pub const NATIVE_COPY_WINDOW: Duration = Duration::from_millis(500);

/// Clipboard text: content is never printed by `Debug` and never written to a log.
#[derive(Clone, Eq, PartialEq)]
pub struct ClipText(Arc<str>);

impl ClipText {
    /// Wrap `text`, refusing anything longer than [`MAX_CLIP_BYTES`].
    pub fn new(text: impl Into<Arc<str>>) -> Result<Self, ClipError> {
        let text: Arc<str> = text.into();
        if text.len() > MAX_CLIP_BYTES {
            return Err(ClipError::TooLarge);
        }
        Ok(Self(text))
    }

    /// Empty clipboard text.
    #[must_use]
    pub fn empty() -> Self {
        Self(Arc::from(""))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0.to_string()
    }

    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn scalar_len(&self) -> usize {
        self.0.chars().count()
    }

    /// Number of lines: hard breaks plus one (an empty text is zero lines).
    #[must_use]
    pub fn line_count(&self) -> usize {
        if self.0.is_empty() {
            0
        } else {
            self.0.bytes().filter(|b| *b == b'\n').count() + 1
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for ClipText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ClipText(<redacted>, {} bytes)", self.0.len())
    }
}

/// Why a clipboard request failed. No variant carries text or a server message.
#[derive(Copy, Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ClipError {
    #[error("clipboard unavailable")]
    Unavailable,
    #[error("clipboard unsupported")]
    Unsupported,
    #[error("clipboard permission denied")]
    Denied,
    #[error("clipboard locked")]
    Locked,
    #[error("clipboard rate limited")]
    RateLimited,
    #[error("clipboard busy")]
    Busy,
    #[error("clipboard request rejected")]
    BadArgs,
    #[error("clipboard text too large")]
    TooLarge,
    #[error("clipboard request timed out")]
    Timeout,
    #[error("clipboard request failed")]
    Failed,
}

impl ClipError {
    /// Does this error mean the clipboard cannot be reached at all (rather than this one request
    /// failing)? Such failures say "clipboard not available" instead of "copy failed".
    #[must_use]
    pub const fn is_unavailable(self) -> bool {
        matches!(
            self,
            ClipError::Unavailable | ClipError::Unsupported | ClipError::Denied | ClipError::Locked
        )
    }
}

/// The transport side of the clipboard: the daemon installs one over the Shell helper client
/// (S-9b). All calls are bounded by the `deadline` the core passes; a sink must not block, and
/// any future it returns is additionally timed out by the runtime.
pub trait ClipboardSink: Send + Sync + 'static {
    /// Replace the clipboard contents with `text` for request `req` (the Reader's queue id,
    /// echoed in the answer). Never clears the clipboard for an empty text: writing `""` is a
    /// normal write of empty text; a failure leaves the old clipboard intact. The sink maps its
    /// transport errors onto [`ClipError`] and never puts content in an error or a log.
    fn set_text(
        &self,
        req: u64,
        text: ClipText,
        deadline: Deadline,
    ) -> BoxFuture<'static, Result<(), ClipError>>;

    /// Read the clipboard text (UTF-8, up to [`MAX_CLIP_BYTES`]) for request `req`.
    fn get_text(
        &self,
        req: u64,
        deadline: Deadline,
    ) -> BoxFuture<'static, Result<ClipText, ClipError>>;

    /// Watch for another client taking clipboard ownership (`Meta.Selection::owner-changed`
    /// through the helper's content-free `ClipboardOwnerChanged` signal). Call `notify` for each
    /// change (it only wakes the Reader, never blocks). The runtime owns this future in its
    /// clipboard watch task: it is cancelled when the Reader loop stops, so a sink must not spawn
    /// an untracked task of its own. A sink with no owner watch (helper v3, no capability)
    /// returns a ready future; a watch that ends or fails may be retried with a bounded backoff
    /// inside the future.
    fn watch_owner(&self, _notify: Arc<dyn Fn() + Send + Sync>) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

/// A clipboard effect emitted by the Reader and executed by the runtime.
#[derive(Clone, Debug)]
pub enum ClipboardEffect {
    /// Write `text`; the answer returns as `BackgroundMsg::Clipboard(ClipboardMsg::Done { req, .. })`.
    Set {
        req: u64,
        text: ClipText,
        deadline: Deadline,
    },
    /// Read the clipboard; the answer returns the same way.
    Get { req: u64, deadline: Deadline },
}

/// The result of a dispatched clipboard operation.
#[derive(Clone, Debug)]
pub enum ClipboardOutcome {
    /// A write finished. No content is echoed back.
    Written,
    /// A read returned this text.
    Text(ClipText),
}

/// A clipboard message from the runtime or the owner watch.
#[derive(Clone, Debug)]
pub enum ClipboardMsg {
    /// The answer to a dispatched operation. Stale or superseded answers are ignored.
    Done {
        req: u64,
        result: Result<ClipboardOutcome, ClipError>,
    },
    /// Another client changed the clipboard owner (`Meta.Selection::owner-changed`).
    OwnerChanged,
}

/// What the queue asked the Reader to do next.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ClipOp {
    Write(ClipText),
    Read { full: bool },
}

impl ClipOp {
    fn kind(&self) -> ClipKind {
        match self {
            ClipOp::Write(_) => ClipKind::Write,
            ClipOp::Read { full } => ClipKind::Read { full: *full },
        }
    }

    fn ttl(&self) -> Duration {
        match self {
            ClipOp::Write(_) => WRITE_DEADLINE,
            ClipOp::Read { .. } => READ_DEADLINE,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum ClipKind {
    Write,
    Read { full: bool },
}

#[derive(Debug)]
struct InFlight {
    req: u64,
    kind: ClipKind,
    deadline: Instant,
    /// A newer request arrived while this one was in flight: its answer belongs to nobody.
    superseded: bool,
}

#[derive(Debug)]
struct Pending {
    op: ClipOp,
}

/// The action the Reader takes after the queue changes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ClipStep {
    Idle,
    /// Wait until `at`: an operation is in flight (or pending behind one).
    Wait(Instant),
    Dispatch(ClipDispatch),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ClipDispatch {
    req: u64,
    op: ClipOp,
    deadline: Instant,
}

/// Result of a matching finish or deadline expiry.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ClipFinish {
    /// The kind that ended, when it was still live (not stale, not superseded).
    ended: Option<ClipKind>,
    step: ClipStep,
}

/// The single clipboard queue (ADR-0021 I-1..I-4): one in flight, one pending (the newest wins),
/// bounded and pure so the ordering, supersede and deadline rules are unit-testable.
#[derive(Debug, Default)]
pub(crate) struct ClipQueue {
    next_req: u64,
    in_flight: Option<InFlight>,
    pending: Option<Pending>,
}

impl ClipQueue {
    fn alloc_req(&mut self) -> u64 {
        self.next_req = self.next_req.wrapping_add(1);
        if self.next_req == 0 {
            self.next_req = 1;
        }
        self.next_req
    }

    fn start(&mut self, op: ClipOp, now: Instant) -> ClipStep {
        let kind = op.kind();
        let deadline = now + op.ttl();
        let req = self.alloc_req();
        self.in_flight = Some(InFlight {
            req,
            kind,
            deadline,
            superseded: false,
        });
        ClipStep::Dispatch(ClipDispatch { req, op, deadline })
    }

    fn wait_or_idle(&self) -> ClipStep {
        match &self.in_flight {
            Some(f) => ClipStep::Wait(f.deadline),
            None => ClipStep::Idle,
        }
    }

    /// Submit an operation at `now`. A newer one supersedes the in-flight one (its answer will be
    /// ignored) and replaces any pending one; the queue still holds at most two entries.
    fn submit(&mut self, op: ClipOp, now: Instant) -> ClipStep {
        if let Some(f) = self.in_flight.as_mut() {
            f.superseded = true;
            self.pending = Some(Pending { op });
            return ClipStep::Wait(f.deadline);
        }
        self.start(op, now)
    }

    /// An answer arrived for `req` at `now`: ignore stale and superseded answers; start the
    /// pending request when this was the live in-flight one.
    fn finish(&mut self, req: u64, now: Instant) -> ClipFinish {
        let Some(f) = self.in_flight.as_ref() else {
            return ClipFinish {
                ended: None,
                step: ClipStep::Idle,
            };
        };
        if f.req != req {
            return ClipFinish {
                ended: None,
                step: self.wait_or_idle(),
            };
        }
        let Some(f) = self.in_flight.take() else {
            return ClipFinish {
                ended: None,
                step: ClipStep::Idle,
            };
        };
        let ended = (!f.superseded).then_some(f.kind);
        let step = match self.pending.take() {
            Some(p) => self.start(p.op, now),
            None => ClipStep::Idle,
        };
        ClipFinish { ended, step }
    }

    /// Advance the deadline of the in-flight operation: expire it when due (unless superseded)
    /// and start the pending one, whose own TTL starts now.
    fn tick(&mut self, now: Instant) -> ClipFinish {
        let Some(f) = self.in_flight.as_ref() else {
            return ClipFinish {
                ended: None,
                step: ClipStep::Idle,
            };
        };
        if now < f.deadline {
            return ClipFinish {
                ended: None,
                step: ClipStep::Wait(f.deadline),
            };
        }
        let Some(f) = self.in_flight.take() else {
            return ClipFinish {
                ended: None,
                step: ClipStep::Idle,
            };
        };
        let ended = (!f.superseded).then_some(f.kind);
        let step = match self.pending.take() {
            Some(p) => self.start(p.op, now),
            None => ClipStep::Idle,
        };
        ClipFinish { ended, step }
    }

    #[cfg(test)]
    fn is_idle(&self) -> bool {
        self.in_flight.is_none() && self.pending.is_none()
    }
}

/// Per-Reader clipboard state: the queue and the native Ctrl+C detection window.
#[derive(Debug, Default)]
pub(crate) struct ClipboardState {
    queue: ClipQueue,
    /// When an unswallowed Ctrl+C reached the application in native selection mode.
    native_copy_at: Option<Instant>,
    /// The utterance now being spoken is clipboard content: never remember it for repeat-last.
    forget_spoken: bool,
}

impl ClipboardState {
    /// Did an unswallowed Ctrl+C happen within [`NATIVE_COPY_WINDOW`] of `now`?
    fn take_native_copy(&mut self, now: Instant) -> bool {
        match self.native_copy_at.take() {
            Some(at) => now.saturating_duration_since(at) <= NATIVE_COPY_WINDOW,
            None => false,
        }
    }

    /// Forget a pending native copy (the selection model left native mode or the user moved).
    pub(crate) fn clear_native_copy(&mut self) {
        self.native_copy_at = None;
    }

    /// Take the "do not remember the utterance" request of a clipboard read.
    pub(crate) fn take_forget_spoken(&mut self) -> bool {
        std::mem::take(&mut self.forget_spoken)
    }
}

impl Reader {
    /// Emit the effects for a queue step: dispatch asks the runtime and arms the deadline.
    fn clip_step(step: ClipStep, fx: &mut ReaderEffects) {
        match step {
            ClipStep::Idle => {}
            ClipStep::Wait(at) => fx.push(ReaderEffect::ArmTimer(at)),
            ClipStep::Dispatch(d) => {
                let eff = match d.op {
                    ClipOp::Write(text) => ClipboardEffect::Set {
                        req: d.req,
                        text,
                        deadline: Deadline(d.deadline),
                    },
                    ClipOp::Read { .. } => ClipboardEffect::Get {
                        req: d.req,
                        deadline: Deadline(d.deadline),
                    },
                };
                fx.push(ReaderEffect::Clipboard(eff));
                fx.push(ReaderEffect::ArmTimer(d.deadline));
            }
        }
    }

    /// Queue a clipboard write (the only write path in the core).
    pub(crate) fn clipboard_write(&mut self, text: ClipText, fx: &mut ReaderEffects) {
        let now = self.now;
        let step = self.clipboard.queue.submit(ClipOp::Write(text), now);
        Self::clip_step(step, fx);
    }

    /// Queue a clipboard read. `full` is the second press of `info.clipboard` (speak the whole
    /// text regardless of length).
    pub(crate) fn clipboard_read(&mut self, full: bool, fx: &mut ReaderEffects) {
        let now = self.now;
        let step = self.clipboard.queue.submit(ClipOp::Read { full }, now);
        Self::clip_step(step, fx);
    }

    /// Record that an unswallowed Ctrl+C reached the page while native selection was active.
    pub(crate) fn note_native_copy(&mut self) {
        self.clipboard.native_copy_at = Some(self.now);
    }

    /// Is this key event an unswallowed Ctrl+C in native selection mode? Only then can an
    /// owner change within [`NATIVE_COPY_WINDOW`] be the browser's answer to our Ctrl+C.
    ///
    /// The chord is matched physically (keycode / compiled `browse.copy` chord) as well as by
    /// the Latin and Cyrillic keysyms, so a Greek or other layout still detects the copy that
    /// reaches the page.
    pub(crate) fn native_copy_key(&self, intent: &gorca_input_api::KeyIntent) -> bool {
        let event = &intent.event;
        if !event.pressed {
            return false;
        }
        if event.modifiers.without_locks() != gorca_input_api::Modifiers::CONTROL {
            return false;
        }
        let keymap_copy = intent.chord.is_some_and(|chord| {
            self.cmd.links.as_ref().is_some_and(|links| {
                let keymap = links.keymap.load_full();
                keymap
                    .lookup(gorca_input_api::ModeKind::Browse, chord, 1)
                    .is_some_and(|bound| {
                        bound.active
                            && crate::commands::CoreCmd::from_id(bound.cmd)
                                == Some(crate::commands::CoreCmd::BrowseCopy)
                    })
            })
        });
        let by_key = matches!(event.keysym, 0x63 | 0x43 | 0x6d3 | 0x6f3)
            || Some(event.keycode) == gorca_input_api::static_keycode("c");
        if !by_key && !keymap_copy {
            return false;
        }
        if !matches!(self.mode, crate::mode::Mode::Browse { .. }) {
            return false;
        }
        self.web.as_ref().is_some_and(|b| {
            matches!(b.mode, crate::browse::WebMode::Browse { .. })
                && b.model == crate::browse::SelectionModel::Native
        })
    }

    /// `info.clipboard` (gorca+C): one read through the queue; `rep >= 2` reads and speaks the
    /// whole text regardless of length (ADR-0034 §2.6).
    pub(crate) fn info_clipboard(&mut self, rep: u8, fx: &mut ReaderEffects) {
        self.clipboard_read(rep >= 2, fx);
    }

    /// Does the `RuntimeGate::VirtualCopy` predicate hold (ADR-0021 SM-7)?
    ///
    /// `mode == Browse`, the selection model is Virtual and the focus is the browse document (the
    /// web layer is in `Browse` on a live document and neither the joined focus node nor the
    /// joined focus key belongs to another document).
    pub(crate) fn virtual_copy_gate_open(&self) -> bool {
        let Some(b) = self.web.as_ref() else {
            return false;
        };
        let crate::browse::WebMode::Browse { doc, .. } = b.mode else {
            return false;
        };
        if b.docs.get(doc).is_none() {
            return false;
        }
        let focus_is_doc = b.focus_node.is_none_or(|(d, _)| d == doc)
            && b.focus_key
                .and_then(|k| b.join.get(k))
                .is_none_or(|(d, _)| d == doc);
        crate::browse::virtual_copy_gate_open(self.mode, b.mode, b.model, focus_is_doc)
    }

    /// Recompute the open-gate bits (pointer emulation + virtual copy) from the state that owns
    /// them. The caller decides whether a `SetGrabSet` follows.
    pub(crate) fn refresh_open_gates(&mut self) {
        let pointer = self.cmd.pointer.open_bits();
        let virtual_copy = if self.virtual_copy_gate_open() {
            crate::commands::RuntimeGate::VirtualCopy.bit()
        } else {
            0
        };
        let preview = if self.representation.is_enabled() {
            crate::commands::RuntimeGate::Preview.bit()
        } else {
            0
        };
        let related = if self.representation.related_enabled() {
            crate::commands::RuntimeGate::Related.bit()
        } else {
            0
        };
        let summaries = if self.representation.summaries_enabled() {
            crate::commands::RuntimeGate::Summaries.bit()
        } else {
            0
        };
        let experience_map = if self.experience.experience_map_enabled() {
            crate::commands::RuntimeGate::ExperienceMap.bit()
        } else {
            0
        };
        let map = if self.representation.map_surface_enabled() {
            crate::commands::RuntimeGate::Map.bit()
        } else {
            0
        };
        self.keys.open_gates =
            pointer | virtual_copy | preview | related | summaries | experience_map | map;
    }

    /// A clipboard answer arrived from the runtime (`BackgroundMsg::Clipboard`).
    pub(crate) fn on_clipboard_msg(&mut self, msg: ClipboardMsg, fx: &mut ReaderEffects) {
        match msg {
            ClipboardMsg::Done { req, result } => self.on_clipboard_done(req, result, fx),
            ClipboardMsg::OwnerChanged => self.on_clipboard_owner_changed(fx),
        }
    }

    fn on_clipboard_owner_changed(&mut self, fx: &mut ReaderEffects) {
        if !self.clipboard.take_native_copy(self.now) {
            return;
        }
        // Only a native-mode copy is announced by an owner change; the selection may have
        // changed since the Ctrl+C, so also require the model to still be native.
        let native = self
            .web
            .as_ref()
            .is_some_and(|b| b.model == crate::browse::SelectionModel::Native);
        if !native {
            return;
        }
        if self.cmd.effective.editing.announce_clipboard {
            self.say(t(M::TextCopied), fx);
        }
    }

    fn on_clipboard_done(
        &mut self,
        req: u64,
        result: Result<ClipboardOutcome, ClipError>,
        fx: &mut ReaderEffects,
    ) {
        let now = self.now;
        let fin = self.clipboard.queue.finish(req, now);
        let Some(kind) = fin.ended else {
            // Stale or superseded: its answer is ignored; a pending request still starts and
            // the current one stays armed.
            Self::clip_step(fin.step, fx);
            return;
        };
        match (kind, result) {
            (ClipKind::Write, Ok(ClipboardOutcome::Written)) => {
                if self.cmd.effective.editing.announce_clipboard {
                    self.say(t(M::TextCopied), fx);
                }
            }
            (ClipKind::Write, Ok(ClipboardOutcome::Text(_))) => {
                self.say_copy_failed(fx);
            }
            (ClipKind::Write, Err(e)) => self.say_copy_error(e, fx),
            (ClipKind::Read { full }, Ok(ClipboardOutcome::Text(text))) => {
                self.say_clipboard_text(&text, full, fx);
            }
            (ClipKind::Read { .. }, Ok(ClipboardOutcome::Written)) => {
                self.say_clipboard_unavailable(fx);
            }
            (ClipKind::Read { .. }, Err(e)) => self.say_clipboard_read_error(e, fx),
        }
        Self::clip_step(fin.step, fx);
    }

    /// The clipboard deadline fired. The runtime's own timeout normally answers first; this is
    /// the Reader's guarantee that a hung sink never leaves the queue stuck.
    pub(crate) fn clipboard_timer(&mut self, now: Instant, fx: &mut ReaderEffects) {
        let fin = self.clipboard.queue.tick(now);
        let Some(kind) = fin.ended else {
            // A superseded expiry is silent; a pending request still starts.
            Self::clip_step(fin.step, fx);
            return;
        };
        match kind {
            ClipKind::Write => self.say_copy_failed(fx),
            ClipKind::Read { .. } => self.say_error(t(M::ClipboardReadFailed), fx),
        }
        Self::clip_step(fin.step, fx);
    }

    fn say_copy_failed(&mut self, fx: &mut ReaderEffects) {
        self.say_error(t(M::ClipboardCopyFailed), fx);
    }

    fn say_copy_error(&mut self, e: ClipError, fx: &mut ReaderEffects) {
        if e.is_unavailable() {
            self.say_error(t(M::ClipboardNotAvailable), fx);
        } else {
            self.say_copy_failed(fx);
        }
    }

    fn say_clipboard_unavailable(&mut self, fx: &mut ReaderEffects) {
        // Failures are not sensitive content; they may enter speech history like any message.
        self.say_error(t(M::ClipboardNotAvailable), fx);
    }

    fn say_clipboard_read_error(&mut self, e: ClipError, fx: &mut ReaderEffects) {
        if e.is_unavailable() {
            self.say_clipboard_unavailable(fx);
        } else {
            self.say_error(t(M::ClipboardReadFailed), fx);
        }
    }

    /// Speak the clipboard text with the privacy rules of ADR-0034 §2.10: whatever was read is
    /// marked sensitive speech (never in speech history, the viewer or diagnostics) and is not
    /// retained after this call.
    fn say_clipboard_text(&mut self, text: &ClipText, full: bool, fx: &mut ReaderEffects) {
        if text.is_empty() {
            self.cmd.quick.no_history = true;
            self.say(t(M::ClipboardEmpty), fx);
            return;
        }
        let lines = text.line_count();
        let chars = text.scalar_len();
        let words = if full || chars <= READ_FULL_SCALARS {
            text.as_str().to_owned()
        } else {
            msg!(ClipboardSummary, lines = lines, chars = chars)
        };
        self.cmd.quick.no_history = true;
        // The content is discarded after this utterance: not in history, not in last-spoken
        // (repeat-last must not bring it back), not in the viewer or diagnostics.
        self.clipboard.forget_spoken = true;
        let before = fx.len();
        if full || chars <= READ_FULL_SCALARS {
            self.say_app(&words, fx);
        } else {
            self.say(&words, fx);
        }
        if let Some(ReaderEffect::Speak(s)) = fx.get(before) {
            self.text.sensitive_utt = Some(s.utterance.id);
        }
    }

    /// `speech.copy_last` (ADR-0034 S-7): copy the last spoken utterance through the queue; a
    /// sensitive utterance is refused (ADR-0007 PW-3).
    pub(crate) fn speech_copy_last(&mut self, fx: &mut ReaderEffects) {
        if self.last_spoken_is_sensitive() {
            self.say_error(t(M::TextNotCopiedProtected), fx);
            return;
        }
        let Some(u) = self.cmd.last_spoken.clone() else {
            self.say(t(M::NothingToRepeat), fx);
            return;
        };
        let text: String = u
            .segments
            .iter()
            .map(|s| &*s.text)
            .collect::<Vec<_>>()
            .join(" ");
        self.queue_text_copy(text, fx);
    }

    /// Copy `text` from a chooser action, speech history or review marks into the clipboard.
    pub(crate) fn copy_text_to_clipboard(&mut self, text: &str, fx: &mut ReaderEffects) {
        self.queue_text_copy(text.to_owned(), fx);
    }

    fn queue_text_copy(&mut self, text: String, fx: &mut ReaderEffects) {
        if text.is_empty() {
            self.say_error(t(M::ClipboardNothingToCopy), fx);
            return;
        }
        match ClipText::new(text) {
            Ok(t) => self.clipboard_write(t, fx),
            Err(_) => self.say_copy_failed(fx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Instant {
        Instant::now() + Duration::from_millis(ms)
    }

    #[test]
    fn clip_text_debug_never_prints_content() {
        let t = ClipText::new("canary-7f3a-secret").expect("fits");
        let dbg = format!("{t:?}");
        assert!(!dbg.contains("canary"), "{dbg}");
        assert!(dbg.contains("redacted"), "{dbg}");
        let op = ClipOp::Write(t.clone());
        let dbg = format!("{op:?}");
        assert!(!dbg.contains("canary"), "{dbg}");
        let eff = ClipboardEffect::Set {
            req: 1,
            text: t.clone(),
            deadline: Deadline(at(0)),
        };
        let dbg = format!("{eff:?}");
        assert!(!dbg.contains("canary"), "{dbg}");
        let msg = ClipboardMsg::Done {
            req: 1,
            result: Ok(ClipboardOutcome::Text(t)),
        };
        let dbg = format!("{msg:?}");
        assert!(!dbg.contains("canary"), "{dbg}");
    }

    #[test]
    fn clip_text_enforces_size_and_counts() {
        assert_eq!(ClipText::new("").expect("empty").line_count(), 0);
        let t = ClipText::new("one\ntwo\n").expect("fits");
        assert_eq!(t.line_count(), 3);
        assert_eq!(t.scalar_len(), 8);
        assert_eq!(t.byte_len(), 8);
        let huge = "a".repeat(MAX_CLIP_BYTES + 1);
        assert_eq!(ClipText::new(huge), Err(ClipError::TooLarge));
        assert!(ClipText::new("a".repeat(MAX_CLIP_BYTES)).is_ok());
        assert!(ClipText::empty().is_empty());
    }

    #[test]
    fn errors_are_unavailable_only_for_transport_failures() {
        assert!(ClipError::Unavailable.is_unavailable());
        assert!(ClipError::Unsupported.is_unavailable());
        assert!(ClipError::Denied.is_unavailable());
        assert!(ClipError::Locked.is_unavailable());
        assert!(!ClipError::Busy.is_unavailable());
        assert!(!ClipError::TooLarge.is_unavailable());
        assert!(!ClipError::Timeout.is_unavailable());
        assert!(!ClipError::Failed.is_unavailable());
    }

    #[test]
    fn queue_dispatches_one_at_a_time_and_a_newer_request_supersedes_the_in_flight_one() {
        let mut q = ClipQueue::default();
        let t0 = at(0);
        let s = q.submit(ClipOp::Write(ClipText::new("a").expect("fits")), t0);
        let ClipStep::Dispatch(d1) = s else {
            panic!("first request must dispatch");
        };
        assert_eq!(d1.deadline, t0 + WRITE_DEADLINE);
        let s = q.submit(ClipOp::Write(ClipText::new("b").expect("fits")), t0);
        assert!(matches!(s, ClipStep::Wait(_)));
        let fin = q.finish(d1.req, t0 + Duration::from_millis(10));
        assert_eq!(fin.ended, None, "the superseded write is ignored");
        let ClipStep::Dispatch(d2) = fin.step else {
            panic!("pending request must start");
        };
        assert_ne!(d2.req, d1.req);
        let fin = q.finish(d2.req, t0 + Duration::from_millis(20));
        assert_eq!(fin.ended, Some(ClipKind::Write));
        assert_eq!(fin.step, ClipStep::Idle);
        assert!(q.is_idle());
    }

    #[test]
    fn newest_request_supersedes_the_in_flight_one_and_only_one_pending_is_kept() {
        let mut q = ClipQueue::default();
        let t0 = at(0);
        let ClipStep::Dispatch(d1) = q.submit(ClipOp::Write(ClipText::new("1").expect("fits")), t0)
        else {
            panic!("dispatch");
        };
        assert!(matches!(
            q.submit(ClipOp::Write(ClipText::new("2").expect("fits")), t0),
            ClipStep::Wait(_)
        ));
        assert!(matches!(
            q.submit(ClipOp::Write(ClipText::new("3").expect("fits")), t0),
            ClipStep::Wait(_)
        ));
        // The superseded answer is ignored and yields no speech, but the newest pending starts.
        let fin = q.finish(d1.req, t0 + Duration::from_millis(5));
        assert_eq!(fin.ended, None);
        let ClipStep::Dispatch(d2) = fin.step else {
            panic!("newest pending must start");
        };
        let ClipOp::Write(text) = &d2.op else {
            panic!("write expected");
        };
        assert_eq!(text.as_str(), "3");
        // The old request's late answer is stale: ignored, no dispatch.
        let fin = q.finish(d1.req, t0 + Duration::from_millis(6));
        assert_eq!(fin.ended, None);
        assert!(matches!(fin.step, ClipStep::Wait(_)));
        let fin = q.finish(d2.req, t0 + Duration::from_millis(7));
        assert_eq!(fin.ended, Some(ClipKind::Write));
        assert_eq!(fin.step, ClipStep::Idle);
        assert!(q.is_idle());
    }

    #[test]
    fn stale_reply_is_ignored_while_in_flight_waits() {
        let mut q = ClipQueue::default();
        let t0 = at(0);
        let ClipStep::Dispatch(d1) = q.submit(ClipOp::Read { full: false }, t0) else {
            panic!("dispatch");
        };
        let fin = q.finish(d1.req.wrapping_add(99), t0);
        assert_eq!(fin.ended, None);
        assert!(matches!(fin.step, ClipStep::Wait(_)));
        let fin = q.finish(d1.req, t0);
        assert_eq!(fin.ended, Some(ClipKind::Read { full: false }));
        assert_eq!(fin.step, ClipStep::Idle);
    }

    #[test]
    fn deadline_expiry_ends_the_in_flight_request_and_starts_pending_with_a_fresh_ttl() {
        let mut q = ClipQueue::default();
        let t0 = at(0);
        let ClipStep::Dispatch(d1) = q.submit(ClipOp::Write(ClipText::new("a").expect("fits")), t0)
        else {
            panic!("dispatch");
        };
        assert_eq!(d1.deadline, t0 + WRITE_DEADLINE);
        assert!(matches!(
            q.submit(ClipOp::Read { full: false }, t0),
            ClipStep::Wait(_)
        ));
        let before = q.tick(t0 + Duration::from_millis(100));
        assert_eq!(before.ended, None);
        assert!(matches!(before.step, ClipStep::Wait(_)));
        let due = q.tick(t0 + WRITE_DEADLINE);
        assert_eq!(due.ended, None, "the superseded write expires silently");
        let ClipStep::Dispatch(d2) = due.step else {
            panic!("pending read must start");
        };
        assert_eq!(d2.deadline, t0 + WRITE_DEADLINE + READ_DEADLINE);
        assert!(matches!(d2.op, ClipOp::Read { full: false }));
        let late = q.tick(t0 + WRITE_DEADLINE + READ_DEADLINE);
        assert_eq!(late.ended, Some(ClipKind::Read { full: false }));
        assert_eq!(late.step, ClipStep::Idle);
    }

    #[test]
    fn deadline_expiry_of_a_superseded_request_is_silent() {
        let mut q = ClipQueue::default();
        let t0 = at(0);
        let ClipStep::Dispatch(d1) = q.submit(ClipOp::Write(ClipText::new("a").expect("fits")), t0)
        else {
            panic!("dispatch");
        };
        assert_eq!(d1.deadline, t0 + WRITE_DEADLINE);
        assert!(matches!(
            q.submit(ClipOp::Write(ClipText::new("b").expect("fits")), t0),
            ClipStep::Wait(_)
        ));
        let fin = q.tick(t0 + WRITE_DEADLINE);
        assert_eq!(fin.ended, None, "the superseded write says nothing");
        let ClipStep::Dispatch(d2) = fin.step else {
            panic!("pending must start");
        };
        let ClipOp::Write(text) = &d2.op else {
            panic!("write");
        };
        assert_eq!(text.as_str(), "b");
    }

    #[test]
    fn native_copy_window_is_five_hundred_ms_and_single_use() {
        let mut s = ClipboardState::default();
        let t = at(0);
        s.native_copy_at = Some(t);
        assert!(s.take_native_copy(t + Duration::from_millis(499)));
        assert!(!s.take_native_copy(t + Duration::from_millis(499)));
        s.native_copy_at = Some(t);
        assert!(!s.take_native_copy(t + Duration::from_millis(501)));
    }
}
