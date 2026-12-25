// SPDX-License-Identifier: GPL-3.0-or-later
//! The review commands as Reader handlers (ADR-0006 4, 5, 6, 7, 8).
//!
//! A command either finishes in the same call (a mirror hit, a valid model: no IPC) or
//! **suspends**: it records a [`Pending`], sends one effect, and resumes when the reply arrives
//! (RS-1: at most one review operation is pending). Commands pressed meanwhile queue (at most 8)
//! and run after it; only the last one speaks. Nothing here awaits (R3).

use gorca_i18n::{MsgId as M, msg, t};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_connector_api::{ActionReq, BackendError};
use gorca_model::TextDelta;
use gorca_model::sem::SemRole;
use gorca_model::{
    ActivateIntent, Activation, AppId, DocAction, DocId, DocNodeId, Epoch, Lookup, NodeKey,
    NodeSnapshot, Prio, PropMask, Segment, SegmentKind, StructFlags,
};
use gorca_output_api::Button;
use gorca_rt::BudgetClass;
use gorca_speech::How;
use smallvec::SmallVec;

use super::build::{NavFetchError, ProbeItem, RrVerdict};
use super::collect;
use super::cursor::{
    BuildId, CycleDir, FlatPos, KindAvail, ModelId, NavReqId, ReviewCursor, ReviewFrom, ReviewKind,
    ReviewNode, ReviewOrigin, ReviewPos, ZoneAnchor, cycle_kind, hash_line,
};
use super::desktop::DesktopStep;
use super::document::{DocModel, doc_line_column, doc_node_text, doc_step};
use super::docwalk::{
    DocStep, WalkCtx, activate_target, doc_for_surface, doc_offset_of, focus_target,
};
use super::flat::{
    Carried, FlatMove, anchor_at_node, anchor_at_target, carry_terminal, flat_step, line_text,
    nearest_line, pos_at, reanchor,
};
use super::marks;
use super::model::{Completeness, LineModel, LineSource, ZoneTarget};
use super::objnav::{NavMove, NavOp, StepResult, is_app_root, step, step_degraded};
use super::pointer::{
    PointerRow, Refusal, doc_node_for_hit, line_pos_at_point, object_node_for_hit, row_for_zone,
};
use super::segment::{Dir, SimpleUnits, TextUnits, Unit, slice};
use super::terminal::held_model;
use super::text::{
    INTERACTIVE_CLASS, INTERACTIVE_WAIT, PREFETCH_CLASS, TextFetchSpec, TextOut, TextStep,
};
use super::validity::{Validity, validity};
use super::zone;
use super::{BuildRequest, LineSayAll, LineSayAllSource, OpState, ReviewMsg, RrCheck};
use crate::SpeechIntent;
use crate::browse::WebMode;
use crate::browse::commands::WebEffect;
use crate::browse::present::{Item, review_node_from};
use crate::commands::CoreCmd;
use crate::focus::FocusState;
use crate::mode::{Mode, ModeMsg};
use crate::present::{PresentContext, entry_of};
use crate::reader::{Reader, ReaderEffect, ReaderEffects};
use crate::text::caret::Reply;
use crate::text::{TextMsg, TextReqId};

/// Safety margin on top of a task's own deadline before the Reader gives up waiting.
const GRACE: Duration = Duration::from_millis(40);
/// A model build gets this long before the Reader degrades (the task publishes at 120 ms).
const BUILD_WAIT: Duration = Duration::from_millis(500);
/// How long a review step waits for a terminal's screen to be read again.
const TERM_WAIT: Duration = Duration::from_millis(400);
/// One review step, queue included, is over after this long: OB-3 and R4 allow the 120 ms Interactive
/// deadline plus 5 ms. Whatever is still unknown then is spoken degraded, with no further IPC.
const STEP_BUDGET: Duration = Duration::from_millis(125);
/// Blank lines one `line_say_all_pump` call may skip before yielding to the Reader loop.
const SAY_ALL_BLANK_SCAN: u32 = 64;
/// Commands that may wait behind a pending operation (ADR-0006 4.3).
const QUEUE_MAX: usize = 8;
/// Fraction of dirty nodes that makes a refresh a full rebuild (VD-3), in percent.
const DIRTY_FULL_PERCENT: usize = 25;

/// The review-side meaning of a command.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum RCmd {
    Obj(NavMove),
    ObjCurrent,
    Flat(FlatMove),
    /// `true` = `review.mode_next`.
    ModeSwitch(bool),
    ToFocus,
    MoveFocus,
    Activate,
    Toggle,
    SimpleToggle,
    FocusFollowsToggle,
    CaretFollowsToggle,
    /// `true` = end of selection, `false` = start.
    Selection(bool),
    CopyMark,
    ToMark,
    Copy,
    Where,
    CaretWhere,
    /// `true` = next surface, `false` = previous.
    Surface(bool),
    ReadWindow,
    StatusBar,
    SayAll,
}

impl RCmd {
    /// Commands that act on the cursor wait for a pending operation; the others cancel it.
    fn cursor_relative(self) -> bool {
        match self {
            RCmd::Obj(_)
            | RCmd::ObjCurrent
            | RCmd::Flat(_)
            | RCmd::ModeSwitch(_)
            | RCmd::Selection(_)
            | RCmd::CopyMark
            | RCmd::Copy
            | RCmd::Surface(_)
            | RCmd::ReadWindow
            | RCmd::SayAll => true,
            RCmd::ToFocus
            | RCmd::MoveFocus
            | RCmd::Activate
            | RCmd::Toggle
            | RCmd::SimpleToggle
            | RCmd::FocusFollowsToggle
            | RCmd::CaretFollowsToggle
            | RCmd::ToMark
            | RCmd::Where
            | RCmd::CaretWhere
            | RCmd::StatusBar => false,
        }
    }
}

/// Every command this arm implements.
const COMMANDS: [(CoreCmd, RCmd); 44] = [
    (CoreCmd::ObjectParent, RCmd::Obj(NavMove::Parent)),
    (CoreCmd::ObjectFirstChild, RCmd::Obj(NavMove::FirstChild)),
    (CoreCmd::ObjectNext, RCmd::Obj(NavMove::Next)),
    (CoreCmd::ObjectPrev, RCmd::Obj(NavMove::Prev)),
    (CoreCmd::ObjectNextInFlow, RCmd::Obj(NavMove::NextInFlow)),
    (CoreCmd::ObjectPrevInFlow, RCmd::Obj(NavMove::PrevInFlow)),
    (CoreCmd::ObjectCurrent, RCmd::ObjCurrent),
    (CoreCmd::ReviewPrevLine, RCmd::Flat(FlatMove::PrevLine)),
    (CoreCmd::ReviewCurLine, RCmd::Flat(FlatMove::CurLine)),
    (CoreCmd::ReviewNextLine, RCmd::Flat(FlatMove::NextLine)),
    (CoreCmd::ReviewPrevWord, RCmd::Flat(FlatMove::PrevWord)),
    (CoreCmd::ReviewCurWord, RCmd::Flat(FlatMove::CurWord)),
    (CoreCmd::ReviewNextWord, RCmd::Flat(FlatMove::NextWord)),
    (CoreCmd::ReviewPrevChar, RCmd::Flat(FlatMove::PrevChar)),
    (CoreCmd::ReviewCurChar, RCmd::Flat(FlatMove::CurChar)),
    (CoreCmd::ReviewNextChar, RCmd::Flat(FlatMove::NextChar)),
    (CoreCmd::ReviewTop, RCmd::Flat(FlatMove::Top)),
    (CoreCmd::ReviewBottom, RCmd::Flat(FlatMove::Bottom)),
    (
        CoreCmd::ReviewStartOfLine,
        RCmd::Flat(FlatMove::StartOfLine),
    ),
    (CoreCmd::ReviewEndOfLine, RCmd::Flat(FlatMove::EndOfLine)),
    (CoreCmd::ReviewModeNext, RCmd::ModeSwitch(true)),
    (CoreCmd::ReviewModePrev, RCmd::ModeSwitch(false)),
    (CoreCmd::ReviewToFocus, RCmd::ToFocus),
    (CoreCmd::ReviewMoveFocus, RCmd::MoveFocus),
    (CoreCmd::ReviewActivate, RCmd::Activate),
    (CoreCmd::ReviewToggle, RCmd::Toggle),
    (CoreCmd::ReviewSimpleToggle, RCmd::SimpleToggle),
    (CoreCmd::ReviewFocusFollowsToggle, RCmd::FocusFollowsToggle),
    (CoreCmd::ReviewCaretFollowsToggle, RCmd::CaretFollowsToggle),
    (CoreCmd::ReviewPrevPage, RCmd::Flat(FlatMove::PrevPage)),
    (CoreCmd::ReviewNextPage, RCmd::Flat(FlatMove::NextPage)),
    (CoreCmd::ReviewAbove, RCmd::Flat(FlatMove::Above)),
    (CoreCmd::ReviewBelow, RCmd::Flat(FlatMove::Below)),
    (CoreCmd::ReviewStartOfSelection, RCmd::Selection(false)),
    (CoreCmd::ReviewEndOfSelection, RCmd::Selection(true)),
    (CoreCmd::ReviewCopyMark, RCmd::CopyMark),
    (CoreCmd::ReviewToMark, RCmd::ToMark),
    (CoreCmd::ReviewCopy, RCmd::Copy),
    (CoreCmd::ReviewWhere, RCmd::Where),
    (CoreCmd::InfoCaretWhere, RCmd::CaretWhere),
    (CoreCmd::ReviewNextSurface, RCmd::Surface(true)),
    (CoreCmd::ReviewPrevSurface, RCmd::Surface(false)),
    (CoreCmd::InfoReadWindow, RCmd::ReadWindow),
    (CoreCmd::InfoStatusBar, RCmd::StatusBar),
];

/// `Some` for every command this arm implements.
pub(crate) fn map_command(c: CoreCmd) -> Option<RCmd> {
    if c == CoreCmd::ReviewSayAll {
        return Some(RCmd::SayAll);
    }
    COMMANDS.iter().find(|(k, _)| *k == c).map(|(_, r)| *r)
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ActStage {
    Focus,
    Select,
    Activate,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum What {
    Nav(NavReqId),
    Build(BuildId),
    StatusBar(NavReqId),
    /// An action request on `node` (the current node or the ancestor chosen for a retry).
    Act(NavReqId, ActStage, NodeKey),
    /// A terminal's screen is being read again before the review step speaks from it.
    Term,
    /// An interactive `AtOffset` line fetch for a text object.
    Text {
        req: TextReqId,
        node: NodeKey,
        offset: u32,
        hint: Option<u32>,
    },
    /// A `TextQuery::Selections` fetch for `review.start_of_selection`/`end_of_selection`.
    Selection {
        req: TextReqId,
        node: NodeKey,
        end: bool,
    },
    /// A `TextOp::SetCaret` for `review.move_focus` ×2.
    MoveCaret {
        req: TextReqId,
        node: NodeKey,
        offset: u32,
    },
}

/// The one suspended review operation (RS-1).
#[derive(Debug)]
pub(crate) struct Pending {
    pub what: What,
    pub cmd: RCmd,
    pub rep: u8,
    pub attempts: u8,
    pub deadline: Instant,
    /// The epoch of the key press this operation answers (R3: a newer epoch supersedes it).
    pub epoch: Epoch,
    pub queued: SmallVec<[(RCmd, u8); QUEUE_MAX]>,
}

/// How an execution ended.
enum Step {
    Done,
    Suspend {
        what: What,
        effect: Box<ReaderEffect>,
        wait: Duration,
    },
}

type Queue = SmallVec<[(RCmd, u8); QUEUE_MAX]>;

/// Which model serves a cursor.
enum Pick {
    Ready(Arc<LineModel>, bool),
    Build(gorca_model::NodeKey),
    Ancestry(NavOp),
    Gone,
}

fn is_surface_role(snap: &NodeSnapshot, parent_is_menubar: bool) -> bool {
    let role = entry_of(snap).sem.role;
    // SF-2: a showing menu is its own surface, unless it is a menu bar's pull-down title.
    collect::is_surface_role(role)
        || (role == SemRole::Menu
            && snap.struct_state().contains(StructFlags::SHOWING)
            && !parent_is_menubar)
}

/// Where a Screen say-all starts in `model` when the cursor is on line `from`. A blank cursor
/// line (a terminal prompt row at the bottom, or left wrap) is skipped forward; when only blank
/// lines remain after it, the say-all wraps to the first spoken line instead of ending silent
/// (VTE say-all, BUG-C).
fn screen_say_start(model: &LineModel, from: u32) -> u32 {
    let len = model.lines.len();
    if len == 0 {
        return 0;
    }
    let last = len.saturating_sub(1);
    let start = usize::try_from(from).unwrap_or(last).min(last);
    let blank = |i: usize| model.lines.get(i).is_none_or(|l| l.text.trim().is_empty());
    if !blank(start) {
        return u32::try_from(start).unwrap_or(0);
    }
    if let Some(i) = (start..len).find(|&i| !blank(i)) {
        return u32::try_from(i).unwrap_or(0);
    }
    model
        .lines
        .iter()
        .position(|l| !l.text.trim().is_empty())
        .map_or(0, |i| u32::try_from(i).unwrap_or(0))
}

impl Reader {
    // ---- entry points -----------------------------------------------------------------------

    /// A review, object or `info.status_bar` command from the key arm.
    pub(crate) fn review_command(
        &mut self,
        c: CoreCmd,
        rep: u8,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        let Some(rc) = map_command(c) else { return };
        // A pending operation past its deadline is over: dropped without a word, the new key
        // speaks (F-3, ADR-0001 R-1: superseded results are never spoken).
        if matches!(&self.review.op, OpState::Pending(p) if now >= p.deadline) {
            self.abandon_pending();
            self.review.counters.review_step_timeout += 1;
        }
        if let OpState::Pending(p) = &mut self.review.op {
            if rc.cursor_relative() {
                if p.queued.len() >= QUEUE_MAX {
                    p.queued.pop();
                    self.review.counters.review_queue_overflow += 1;
                }
                p.queued.push((rc, rep));
                return;
            }
            // A command that does not depend on the cursor cancels the pending one.
            self.abandon_pending();
        }
        self.review.step_started = Some(now);
        self.exec(rc, rep, 0, Queue::new(), now, fx);
    }

    pub(crate) fn review_message(&mut self, m: ReviewMsg, fx: &mut ReaderEffects) {
        let now = self.now;
        match m {
            ReviewMsg::NavFetched { req, result } => {
                let Some(p) = self.take_pending(|w| w == What::Nav(req)) else {
                    return;
                };
                self.resume(p, result.err(), now, fx);
            }
            ReviewMsg::Built { build, result } => self.on_built(build, result, now, fx),
            ReviewMsg::Revalidated { model, verdict } => {
                self.review_revalidated(model, &verdict, now, fx);
            }
            ReviewMsg::StatusBarFound { req, result } => {
                let Some(p) = self.take_pending(|w| w == What::StatusBar(req)) else {
                    return;
                };
                match result {
                    Ok(Some(bar)) => {
                        self.speak_status_bar(bar, p.rep, fx);
                    }
                    Ok(None) | Err(_) => self.status_bar_fallback(fx),
                }
                self.finish_queue(p.queued, now, fx);
            }
            ReviewMsg::ActionDone { req, result } => {
                let Some(p) = self.take_pending(|w| matches!(w, What::Act(r, _, _) if r == req))
                else {
                    return;
                };
                let What::Act(_, stage, node) = p.what else {
                    return;
                };
                self.on_action_done(stage, node, result, p, now, fx);
            }
            ReviewMsg::JumpTo { target, why } => {
                self.review_jump_to(target, why, fx);
            }
        }
    }

    /// Timer: a pending operation whose reply never came ends degraded (ADR-0006 4.3).
    pub(crate) fn review_timer(&mut self, now: Instant, fx: &mut ReaderEffects) {
        self.expire_late(now, fx);
        // The runtime keeps one timer slot and clears it when it fires: whatever is still
        // outstanding is armed again (F-3).
        if let OpState::Pending(p) = &self.review.op {
            fx.push(ReaderEffect::ArmTimer(p.deadline));
        }
        if self.review.line_say_all.is_some() {
            self.line_say_all_pump(fx);
        }
    }

    /// Focus moved while review is active: review follows it by default (ADR-0006 4.1).
    pub(crate) fn review_focus_changed(&mut self, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Review { .. }) {
            return;
        }
        if self.cmd.effective.review.focus_follows {
            // RV-3a: a focus move while review follows focus leaves review and forces Object
            // review for the next entry.
            self.review.force_object = true;
            self.abandon_pending();
            self.on_mode(ModeMsg::ExitReview, fx);
            return;
        }
        // RV-3a: a caret/focus move inside the web document switches review to Document at the
        // focused doc node (no extra speech; the focus presentation speaks). Only nodes that
        // belong to a live document mirror count: browser chrome keeps the review cursor where
        // it was (R4-4).
        let Some((node, _)) = self.last_focus else {
            return;
        };
        if let Some((doc, dnode)) = self.focus_doc_ref(node)
            && let Some(model) = self.doc_model_for(doc)
        {
            let pos = model
                .with_doc(|d| doc_offset_of(d, dnode))
                .and_then(|o| model.pos_for_flat(o));
            self.set_cursor(ReviewCursor {
                nav: ReviewNode::Doc { doc, node: dnode },
                pos: ReviewPos::Document(pos),
            });
        }
    }

    /// The document node a focus event belongs to: joined nodes, a document root, and native
    /// descendants of either (walking parents at most 16 hops). Chrome outside the mirror
    /// answers `None` (R4-4).
    fn focus_doc_ref(&self, node: NodeKey) -> Option<(DocId, DocNodeId)> {
        let (docs, join) = self.web_parts()?;
        let mut cur = node;
        for _ in 0..16 {
            if let Some((doc, dnode)) = join.get(cur)
                && docs.get(doc).is_some()
            {
                return Some((doc, dnode));
            }
            if let Some(h) = docs.by_root(cur) {
                let root = h
                    .read
                    .with(gorca_doc::web::WebDoc::root)
                    .unwrap_or_else(|| DocNodeId::from_parts(0, 0));
                return Some((h.doc, root));
            }
            let Lookup::Hit(v) = self.dir.view(cur) else {
                return None;
            };
            if !v.snap.have().contains(PropMask::PARENT) {
                return None;
            }
            cur = v.snap.parent()?;
        }
        None
    }

    /// Drop the pending review operation and its mode-switch/announcement state.
    pub(crate) fn review_cancel_pending(&mut self) {
        self.abandon_pending();
    }

    /// Clear the mode-switch target and queued kind/report announcement of an operation that
    /// was abandoned (failed build, jump, pointer hit) rather than resumed.
    pub(super) fn clear_pending_switch(&mut self) {
        self.review.switch_target = None;
        self.review.pending_kind = None;
        self.review.pending_phrase = None;
    }

    /// Drop the pending operation and its switch/announcement state (an interrupted step).
    pub(super) fn abandon_pending(&mut self) {
        self.review.op = OpState::Idle;
        self.clear_pending_switch();
    }

    pub(crate) fn review_app_gone(&mut self, app: gorca_model::AppId, fx: &mut ReaderEffects) {
        let doc_app = match self.mode {
            Mode::Review { cursor, .. } => match cursor.nav {
                ReviewNode::Doc { doc, .. } => self
                    .review
                    .doc
                    .as_ref()
                    .filter(|m| m.doc == doc)
                    .map(|m| m.app),
                ReviewNode::Node(_) | ReviewNode::Desktop => None,
            },
            Mode::Focus
            | Mode::Browse { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => None,
        };
        self.review.forget_app(app);
        let in_app = matches!(self.mode, Mode::Review { cursor, .. }
            if cursor.nav.node().is_some_and(|n| n.app == app))
            || doc_app == Some(app);
        if in_app {
            self.review.counters.review_surface_gone += 1;
            self.abandon_pending();
            self.on_mode(ModeMsg::ExitReview, fx);
        }
    }

    fn expire_late(&mut self, now: Instant, fx: &mut ReaderEffects) {
        let late = matches!(&self.review.op, OpState::Pending(p) if now >= p.deadline);
        if !late {
            return;
        }
        let Some(p) = self.take_pending(|_| true) else {
            return;
        };
        self.review.counters.review_step_timeout += 1;
        // The degraded step (OB-4); queued commands are dropped.
        let attempts = self.review.limits.nav_suspensions;
        self.exec(p.cmd, p.rep, attempts, Queue::new(), now, fx);
    }

    fn take_pending(&mut self, pick: impl Fn(What) -> bool) -> Option<Pending> {
        match &self.review.op {
            OpState::Pending(p) if pick(p.what) => {}
            OpState::Pending(_) | OpState::Idle => return None,
        }
        match std::mem::replace(&mut self.review.op, OpState::Idle) {
            OpState::Pending(p) => Some(*p),
            OpState::Idle => None,
        }
    }

    /// Continue a command whose fetch finished (or failed).
    fn resume(
        &mut self,
        p: Pending,
        err: Option<NavFetchError>,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        if self.superseded(&p) {
            return;
        }
        let attempts = match err {
            None => p.attempts,
            Some(e) => {
                if e == NavFetchError::Timeout {
                    self.review.counters.review_step_timeout += 1;
                }
                // No more fetching for this step: the degraded move (OB-4).
                self.review.limits.nav_suspensions
            }
        };
        self.exec(p.cmd, p.rep, attempts, p.queued, now, fx);
    }

    /// A result whose key press was followed by another one (any key advances the epoch) and with
    /// nothing queued is stale: it is dropped, never spoken (R3, ADR-0001 R-1).
    fn superseded(&mut self, p: &Pending) -> bool {
        let stale = p.queued.is_empty() && self.epoch.current() > p.epoch;
        if stale {
            self.review.counters.review_superseded += 1;
        }
        stale
    }

    /// OB-3: the step's whole budget is spent; nothing more is fetched for it or its queue.
    fn budget_spent(&self, now: Instant) -> bool {
        self.review
            .step_started
            .is_some_and(|s| now >= s + STEP_BUDGET)
    }

    fn exec(
        &mut self,
        rc: RCmd,
        rep: u8,
        attempts: u8,
        queued: Queue,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        // With commands waiting behind it, this one is superseded: it runs, but stays silent.
        let step = if queued.is_empty() {
            let mut tmp = ReaderEffects::new();
            let step = self.exec_inner(rc, rep, attempts, now, &mut tmp);
            if !matches!(step, Step::Suspend { .. }) {
                self.attach_pending(&mut tmp);
            }
            fx.extend(tmp);
            step
        } else {
            let mut tmp = ReaderEffects::new();
            let step = self.exec_inner(rc, rep, attempts, now, &mut tmp);
            fx.extend(
                tmp.into_iter()
                    .filter(|e| !matches!(e, ReaderEffect::Speak(_))),
            );
            step
        };
        if !matches!(&step, Step::Suspend { .. }) {
            self.review.switch_target = None;
        }
        match self.settle(step, (rc, rep, attempts), queued, now, fx) {
            None => {}
            Some(rest) => self.finish_queue(rest, now, fx),
        }
    }

    /// Put a pending kind word (ADR-0035 2.5) and report phrase (2.8) in front of the first
    /// utterance of this step, with the kind's mode cue after it. When the step has no
    /// utterance of its own, one carries just the announcement.
    fn attach_pending(&mut self, fx: &mut ReaderEffects) {
        let kind = self.review.pending_kind.take();
        let phrase = self.review.pending_phrase.take();
        // A finished step consumes the suspended mode switch; a queued ModeSwitch is a new key.
        self.review.switch_target = None;
        if kind.is_none() && phrase.is_none() {
            return;
        }
        let (word, cue) = match kind {
            Some(k) => {
                let base = self.mode_announce(crate::browse::ModeWord::Focus);
                (base.word.map(|_| k.kind.label()), base.cue)
            }
            None => (None, None),
        };
        let mut texts: Vec<&'static str> = Vec::new();
        if let Some(w) = word {
            texts.push(w);
        }
        if let Some(p) = phrase {
            texts.push(p);
        }
        if texts.is_empty() {
            if let Some(c) = cue {
                fx.push(ReaderEffect::Cue(c));
            }
            return;
        }
        let mut after = None;
        for (i, e) in fx.iter_mut().enumerate() {
            if let ReaderEffect::Speak(intent) = e {
                for (at, text) in texts.iter().enumerate() {
                    intent
                        .utterance
                        .segments
                        .insert(at, Segment::new(Arc::from(*text), SegmentKind::Text));
                }
                after = Some(i);
                break;
            }
        }
        if let Some(i) = after {
            if let Some(c) = cue {
                fx.insert(i + 1, ReaderEffect::Cue(c));
            }
            return;
        }
        let id = self.utt_id();
        let mut u = crate::present::message("", id, self.epoch.current());
        u.prio = Prio::Interrupt;
        u.segments.clear();
        for text in texts {
            u.segments
                .push(Segment::new(Arc::from(text), SegmentKind::Text));
        }
        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
        if let Some(c) = cue {
            fx.push(ReaderEffect::Cue(c));
        }
    }

    /// A finished step lets the queue run (`Some(queue)`); a suspended one keeps it.
    fn settle(
        &mut self,
        step: Step,
        (rc, rep, attempts): (RCmd, u8, u8),
        queued: Queue,
        now: Instant,
        fx: &mut ReaderEffects,
    ) -> Option<Queue> {
        match step {
            Step::Done => Some(queued),
            Step::Suspend { what, effect, wait } => {
                let mut deadline = now + wait + GRACE;
                if !matches!(what, What::Build(_))
                    && let Some(s) = self.review.step_started
                {
                    // All suspensions of one step share one budget (OB-3, F-2).
                    let end = (s + STEP_BUDGET).max(now + Duration::from_millis(1));
                    deadline = deadline.min(end);
                }
                self.review.op = OpState::Pending(Box::new(Pending {
                    what,
                    cmd: rc,
                    rep,
                    attempts: attempts.saturating_add(1),
                    deadline,
                    epoch: self.epoch.current(),
                    queued,
                }));
                fx.push(*effect);
                fx.push(ReaderEffect::ArmTimer(deadline));
                None
            }
        }
    }

    /// Run the commands pressed while an operation was pending; only the last one speaks.
    fn finish_queue(&mut self, mut queued: Queue, now: Instant, fx: &mut ReaderEffects) {
        while !queued.is_empty() {
            let (c, r) = queued.remove(0);
            let last = queued.is_empty();
            let mut tmp = ReaderEffects::new();
            let step = self.exec_inner(c, r, 0, now, &mut tmp);
            if !matches!(&step, Step::Suspend { .. }) {
                self.review.switch_target = None;
            }
            if last && !matches!(&step, Step::Suspend { .. }) {
                self.attach_pending(&mut tmp);
            }
            for e in tmp {
                // Superseded results are never spoken (ADR-0001 R-1).
                if matches!(e, ReaderEffect::Speak(_)) && !last {
                    continue;
                }
                fx.push(e);
            }
            let rest = std::mem::take(&mut queued);
            match self.settle(step, (c, r, 0), rest, now, fx) {
                None => return,
                Some(q) => queued = q,
            }
        }
    }

    // ---- cursor helpers ---------------------------------------------------------------------

    pub(crate) fn cursor(&self) -> Option<ReviewCursor> {
        match self.mode {
            Mode::Review { cursor, .. } => Some(cursor),
            Mode::Focus
            | Mode::Browse { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => None,
        }
    }

    pub(crate) fn set_cursor(&mut self, cursor: ReviewCursor) {
        // A cursor move is not a mode change: no epoch advance, no grab-set churn.
        if let Mode::Review { origin, .. } = self.mode {
            self.mode = Mode::Review { origin, cursor };
        }
    }

    /// The cursor, entering review at the focus when it is not active (ADR-0006 4.1).
    fn cursor_or_enter(&mut self, fx: &mut ReaderEffects) -> Option<ReviewCursor> {
        if let Some(c) = self.cursor() {
            return Some(c);
        }
        if matches!(
            self.mode,
            Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. }
        ) {
            return None;
        }
        // RV-3a: entering review from browse starts in Document when a document mirror
        // exists (zero IPC, lazy model; the browse cursor's flat offset anchors the line).
        if let Mode::Browse { doc, sticky } = self.mode
            && let Some((nav, pos)) = self.browse_doc_entry(doc)
        {
            let cursor = ReviewCursor {
                nav,
                pos: ReviewPos::Document(pos),
            };
            self.review.force_object = false;
            self.on_mode(
                ModeMsg::EnterReview {
                    origin: ReviewOrigin {
                        node: nav,
                        from: ReviewFrom::Browse { doc, sticky },
                    },
                    cursor,
                },
                fx,
            );
            return Some(cursor);
        }
        let Some(node) = self.current_node() else {
            self.say_error(t(M::NoFocus), fx);
            return None;
        };
        let from = match self.mode {
            Mode::Browse { doc, sticky } => ReviewFrom::Browse { doc, sticky },
            Mode::Focus
            | Mode::Review { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => ReviewFrom::Focus,
        };
        let kind = if !matches!(self.mode, Mode::Browse { .. }) && self.review.force_object {
            self.review.force_object = false;
            ReviewKind::Object
        } else {
            self.review.default_kind
        };
        let cursor = ReviewCursor::at(node, kind);
        self.on_mode(
            ModeMsg::EnterReview {
                origin: ReviewOrigin {
                    node: ReviewNode::Node(node),
                    from,
                },
                cursor,
            },
            fx,
        );
        Some(cursor)
    }

    /// The RV-3a document entry for a browse mode: the lazy model and the line at the browse
    /// cursor's flat offset (or document start). `None` when no live document mirror exists.
    fn browse_doc_entry(&mut self, doc: DocId) -> Option<(ReviewNode, Option<FlatPos>)> {
        let cur = match self.web.as_ref().map(|b| b.mode) {
            Some(WebMode::Browse { doc: d, cur, .. }) if d == doc => Some(cur),
            _ => None,
        };
        let model = self.doc_model_for(doc)?;
        let off = cur.map_or(0, |c| {
            model.with_doc(|d| {
                if c.local == 0 {
                    doc_offset_of(d, c.node)
                        .or_else(|| crate::browse::cursor::offset_of(d, c))
                        .unwrap_or(0)
                } else {
                    crate::browse::cursor::offset_of(d, c).unwrap_or(0)
                }
            })
        });
        let pos = model.pos_for_flat(off);
        let node = cur
            .map(|c| c.node)
            .or_else(|| model.with_doc(gorca_doc::web::WebDoc::root))?;
        Some((ReviewNode::Doc { doc, node }, pos))
    }

    /// The navigator, or a live stand-in when it was removed (ADR-0006 13).
    fn live_nav(&mut self, cur: &ReviewCursor) -> Option<NodeKey> {
        let ReviewNode::Node(nav) = cur.nav else {
            return None;
        };
        match self.dir.view(nav) {
            Lookup::Hit(_) | Lookup::Miss => Some(nav),
            Lookup::Gone => {
                self.review.counters.review_nav_gone += 1;
                let origin = match self.mode {
                    Mode::Review { origin, .. } => origin.node.node(),
                    Mode::Focus
                    | Mode::Browse { .. }
                    | Mode::PassThrough { .. }
                    | Mode::InputHelp { .. }
                    | Mode::Chooser { .. }
                    | Mode::Prompt { .. }
                    | Mode::Map { .. } => None,
                };
                let alive = |k: &NodeKey| !matches!(self.dir.view(*k), Lookup::Gone);
                // A text window remembers the surface it was anchored on: when its node is
                // gone that surface root (ADR-0006 13) is the first live stand-in.
                let surface = self
                    .review
                    .text
                    .as_ref()
                    .filter(|m| m.node == nav)
                    .map(|m| m.surface);
                let stand_in = surface
                    .filter(alive)
                    .or_else(|| origin.filter(alive))
                    .or_else(|| self.current_node().filter(alive));
                if let Some(k) = stand_in {
                    self.set_cursor(ReviewCursor::at(k, cur.kind()));
                }
                stand_in
            }
        }
    }

    /// The native navigator for commands that still only work on mirror nodes; a document or
    /// desktop navigator is answered as unavailable until its slice lands.
    fn live_nav_or_say(&mut self, cur: &ReviewCursor, fx: &mut ReaderEffects) -> Option<NodeKey> {
        if !matches!(cur.nav, ReviewNode::Node(_)) {
            self.say(t(M::ReviewUnavailable), fx);
            return None;
        }
        let Some(k) = self.live_nav(cur) else {
            self.exit_lost(fx);
            return None;
        };
        Some(k)
    }

    /// The first document flat position at a navigator, creating/reusing the lazy model.
    fn anchor_doc_nav(&mut self, nav: ReviewNode) -> Option<FlatPos> {
        let (doc, _) = self.doc_ref_for(nav)?;
        let model = self.doc_model_for(doc)?;
        self.doc_anchor_pos(&model, nav)
    }

    /// Move the navigator to a review node (RC-1): the position follows it in the current kind.
    fn move_nav_node(&mut self, nav: ReviewNode) {
        let Some(cur) = self.cursor() else { return };
        let pos = match cur.kind() {
            ReviewKind::Object => ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
            ReviewKind::Screen => {
                let p = match nav {
                    ReviewNode::Node(k) => self
                        .review
                        .cur
                        .as_ref()
                        .filter(|m| m.app == k.app)
                        .and_then(|m| self.anchor_for(m, k)),
                    ReviewNode::Doc { .. } | ReviewNode::Desktop => None,
                };
                let p = p.or_else(|| self.anchor_doc_nav(nav));
                ReviewPos::Screen(p)
            }
            ReviewKind::Document => ReviewPos::Document(self.anchor_doc_nav(nav)),
        };
        self.set_cursor(ReviewCursor { nav, pos });
    }

    /// Whether object navigation over `nav` walks a document mirror (doc node, or a native node
    /// joined to / rooted at one): zero IPC over the `WebDoc` tree.
    fn nav_joined_doc(&self, nav: ReviewNode) -> bool {
        match nav {
            ReviewNode::Doc { .. } => true,
            ReviewNode::Node(k) => self.web_parts().is_some_and(|(docs, join)| {
                join.get(k).is_some_and(|(d, _)| docs.get(d).is_some()) || docs.by_root(k).is_some()
            }),
            ReviewNode::Desktop => false,
        }
    }

    /// Move the navigator (RC-1): the position follows it.
    fn move_nav(&mut self, k: NodeKey) {
        let Some(cur) = self.cursor() else { return };
        let pos = match cur.pos {
            ReviewPos::Object { .. } => ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
            ReviewPos::Screen(_) => {
                let p = self
                    .review
                    .cur
                    .as_ref()
                    .filter(|m| m.app == k.app)
                    .and_then(|m| self.anchor_for(m, k));
                ReviewPos::Screen(p)
            }
            ReviewPos::Document(_) => ReviewPos::Document(None),
        };
        self.set_cursor(ReviewCursor {
            nav: ReviewNode::Node(k),
            pos,
        });
    }

    /// RC-1: the first zone of `k`, else of its nearest ancestor, else of its first descendant.
    fn anchor_for(&self, m: &LineModel, k: NodeKey) -> Option<FlatPos> {
        if let Some(p) = anchor_at_node(m, k) {
            return Some(p);
        }
        let mut cur = k;
        for _ in 0..16 {
            let Lookup::Hit(v) = self.dir.view(cur) else {
                break;
            };
            let Some(parent) = v.snap.parent() else { break };
            if let Some(p) = anchor_at_node(m, parent) {
                return Some(p);
            }
            cur = parent;
        }
        let mut stack = vec![k];
        let mut seen = 0;
        while let Some(n) = stack.pop() {
            seen += 1;
            if seen > 64 {
                break;
            }
            if let Some(p) = anchor_at_node(m, n) {
                return Some(p);
            }
            if let Lookup::Hit(v) = self.dir.view(n)
                && let gorca_model::ChildList::Known(kids) = &v.snap.children()
            {
                stack.extend(kids.iter().rev().copied());
            }
        }
        None
    }

    /// RC-1 for a document target: its first zone when the surface model carries one (S-12).
    fn anchor_for_target(&self, m: &LineModel, target: ZoneTarget) -> Option<FlatPos> {
        if let Some(p) = anchor_at_target(m, &target) {
            return Some(p);
        }
        let ZoneTarget::Node(k) = target else {
            return None;
        };
        self.anchor_for(m, k)
    }

    fn anchor_for_nav(&self, m: &LineModel, nav: ReviewNode) -> Option<FlatPos> {
        match nav {
            ReviewNode::Node(k) => self.anchor_for(m, k),
            ReviewNode::Doc { doc, node } => {
                self.anchor_for_target(m, ZoneTarget::Doc { doc, node })
            }
            ReviewNode::Desktop => None,
        }
    }

    // ---- document review helpers (ADR-0035 2.3, 2.6) ---------------------------------------

    pub(crate) fn web_parts(
        &self,
    ) -> Option<(&crate::doc_actor::DocDirectory, &crate::doc_actor::WebJoin)> {
        self.web
            .as_ref()
            .map(|b| (b.docs.as_ref(), b.join.as_ref()))
    }

    fn active_doc(&self) -> Option<DocId> {
        self.web.as_ref().and_then(|b| b.mode.doc().or(b.active))
    }

    /// The lazy document model of `doc`, reusing the cached one for the same document.
    pub(crate) fn doc_model_for(&mut self, doc: DocId) -> Option<DocModel> {
        let (app, root, read) = {
            let h = self.web.as_ref()?.docs.get(doc)?;
            (h.app, h.root, h.read.clone())
        };
        if let Some(m) = self.review.doc.as_ref()
            && m.doc == doc
            && m.app == app
        {
            return Some(m.clone());
        }
        let id = ModelId(self.review.id());
        let m = DocModel::new(doc, app, root, read, id);
        self.review.doc = Some(m.clone());
        Some(m)
    }

    /// The live document and doc node a navigator names, crossing `WebJoin` for a native node
    /// and the surface's document for browser chrome (ADR-0035 2.2 source selection).
    fn doc_ref_for(&self, nav: ReviewNode) -> Option<(DocId, DocNodeId)> {
        let (docs, join) = self.web_parts()?;
        match nav {
            ReviewNode::Doc { doc, node } => {
                docs.get(doc)?;
                Some((doc, node))
            }
            ReviewNode::Node(k) => {
                if let Some((d, n)) = join.get(k)
                    && docs.get(d).is_some()
                {
                    return Some((d, n));
                }
                if let Some(h) = docs.by_root(k) {
                    let root = h
                        .read
                        .with(gorca_doc::web::WebDoc::root)
                        .unwrap_or_else(|| DocNodeId::from_parts(0, 0));
                    return Some((h.doc, root));
                }
                let active = self.active_doc();
                let surface = self.surface_of(k).unwrap_or(k);
                let d = doc_for_surface(join, docs, active, k.app, surface, &*self.dir)?;
                let root = docs.get(d)?.read.with(gorca_doc::web::WebDoc::root)?;
                Some((d, root))
            }
            ReviewNode::Desktop => None,
        }
    }

    /// The document model to run flat moves over, when the cursor's navigator has a live
    /// document mirror (Document kind, Screen over Document, or a doc navigator).
    fn doc_source_model(&mut self, nav: ReviewNode) -> Option<DocModel> {
        let (doc, _) = self.doc_ref_for(nav)?;
        self.doc_model_for(doc)
    }

    /// The first flat position at a navigator's doc node, else document start.
    fn doc_anchor_pos(&self, model: &DocModel, nav: ReviewNode) -> Option<FlatPos> {
        let off = match nav {
            ReviewNode::Doc { doc, node } if doc == model.doc => {
                model.with_doc(|d| doc_offset_of(d, node).unwrap_or(0))
            }
            ReviewNode::Node(k) => {
                let (docs, join) = self.web_parts()?;
                let (doc, node) = join.get(k)?;
                docs.get(doc)?;
                if doc == model.doc {
                    model.with_doc(|d| doc_offset_of(d, node).unwrap_or(0))
                } else {
                    0
                }
            }
            ReviewNode::Doc { .. } | ReviewNode::Desktop => 0,
        };
        model.pos_for_flat(off).or_else(|| model.pos_for_flat(0))
    }

    /// Live kind availability (ADR-0035 2.5): Document needs a live document mirror for the
    /// surface/node; Screen is unavailable only on the desktop root.
    fn live_kind_avail(&self, nav: ReviewNode) -> KindAvail {
        let has_doc = self.doc_ref_for(nav).is_some();
        let mut a = KindAvail::of(nav, has_doc);
        if nav.is_doc() && !has_doc {
            a.document = false;
            a.screen = false;
        }
        a
    }

    /// Fallback when the current document mirror went away (RE-1): Object review at the still
    /// live surface root/origin, or leave review.
    fn doc_lost(&mut self, cur: &ReviewCursor, fx: &mut ReaderEffects) -> Step {
        let surface = self
            .review
            .doc
            .as_ref()
            .filter(|m| match cur.nav {
                ReviewNode::Doc { doc, .. } => m.doc == doc,
                ReviewNode::Node(_) | ReviewNode::Desktop => true,
            })
            .map(|m| m.surface);
        self.review.doc = None;
        let origin = match self.mode {
            Mode::Review { origin, .. } => origin.node.node(),
            Mode::Focus
            | Mode::Browse { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => None,
        };
        let key = match cur.nav {
            ReviewNode::Node(k) => Some(k),
            ReviewNode::Doc { .. } => surface.or(origin).or_else(|| self.current_node()),
            ReviewNode::Desktop => None,
        };
        let Some(k) = key.filter(|k| !matches!(self.dir.view(*k), Lookup::Gone)) else {
            self.review.counters.review_surface_gone += 1;
            self.on_mode(ModeMsg::ExitReview, fx);
            return Step::Done;
        };
        self.set_cursor(ReviewCursor::at(k, ReviewKind::Object));
        self.speak_object(k, 1, 0, fx)
    }

    /// Compose and speak review items through the one presentation pipeline (PresIr rendering,
    /// `report.*` filters, `browse.description_pause`, verbaliser).
    fn speak_review_items(&mut self, items: &[Item], secret: bool, fx: &mut ReaderEffects) {
        let shown = self.report_items(items);
        let id = self.utt_id();
        let mut u = crate::present::message("", id, self.epoch.current());
        u.prio = Prio::Interrupt;
        u.may_refine = false;
        u.segments.clear();
        u.segments.extend(crate::browse::present::segments(
            &shown,
            &self.verbalize_opts(),
        ));
        if !self.cmd.effective.browse.description_pause {
            crate::browse::present::strip_pause(&mut u);
        }
        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
        self.braille_review_items(&shown, secret, fx);
    }

    /// Speak one document node in object review (fused doc semantics, secret text never read).
    fn speak_doc_node(
        &mut self,
        doc: DocId,
        node: DocNodeId,
        rep: u8,
        fx: &mut ReaderEffects,
    ) -> Step {
        let Some(h) = self.web.as_ref().and_then(|b| b.docs.get(doc)) else {
            self.review.doc = None;
            self.say(t(M::ReviewObjectGone), fx);
            return Step::Done;
        };
        if rep >= 2 {
            let name = h
                .read
                .with(|d| crate::browse::present::element_label(d, node).to_string());
            if name.is_empty() {
                self.say(t(M::WordObject), fx);
            } else {
                let spelled = self.review_spell(&name);
                self.say(&spelled, fx);
            }
            return Step::Done;
        }
        let secret = h.read.with(|d| crate::speakable::secret(d, node));
        let items = h.read.with(|d| review_node_from(d, node));
        if items.is_empty() {
            self.say(t(M::ReviewObjectGone), fx);
            return Step::Done;
        }
        self.speak_review_items(&items, secret, fx);
        Step::Done
    }

    /// Object review over one doc node: its composed description text, moved by word/char.
    #[allow(clippy::too_many_arguments)]
    fn exec_object_text_doc(
        &mut self,
        cur: &ReviewCursor,
        doc: DocId,
        node: DocNodeId,
        offset: u32,
        mv: FlatMove,
        rep: u8,
        fx: &mut ReaderEffects,
    ) -> Step {
        let Some(h) = self.web.as_ref().and_then(|b| b.docs.get(doc)) else {
            return self.doc_lost(cur, fx);
        };
        let text = h.read.with(|d| doc_node_text(d, node));
        let secret = h.read.with(|d| crate::speakable::secret(d, node));
        let units = SimpleUnits;
        let (new_offset, said, boundary) = match mv {
            FlatMove::CurLine => (offset, text.clone(), false),
            FlatMove::PrevLine
            | FlatMove::Top
            | FlatMove::StartOfLine
            | FlatMove::PrevPage
            | FlatMove::Above => {
                let edge = matches!(
                    mv,
                    FlatMove::PrevLine | FlatMove::PrevPage | FlatMove::Above
                );
                (
                    if edge { offset } else { 0 },
                    if edge {
                        t(M::ReviewTop).to_owned()
                    } else {
                        text.clone()
                    },
                    edge,
                )
            }
            FlatMove::NextLine
            | FlatMove::Bottom
            | FlatMove::EndOfLine
            | FlatMove::NextPage
            | FlatMove::Below => {
                let edge = matches!(
                    mv,
                    FlatMove::NextLine | FlatMove::NextPage | FlatMove::Below
                );
                (
                    if edge { offset } else { 0 },
                    if edge {
                        t(M::ReviewBottom).to_owned()
                    } else {
                        text.clone()
                    },
                    edge,
                )
            }
            FlatMove::CurWord | FlatMove::CurChar => {
                let unit = if mv == FlatMove::CurWord {
                    Unit::Word
                } else {
                    Unit::Char
                };
                let s = units
                    .at(&text, offset, unit)
                    .map(|r| slice(&text, &r))
                    .unwrap_or_default();
                (offset, s, false)
            }
            FlatMove::NextWord | FlatMove::PrevWord | FlatMove::NextChar | FlatMove::PrevChar => {
                let unit = if matches!(mv, FlatMove::NextWord | FlatMove::PrevWord) {
                    Unit::Word
                } else {
                    Unit::Char
                };
                let dir = if matches!(mv, FlatMove::NextWord | FlatMove::NextChar) {
                    Dir::Fwd
                } else {
                    Dir::Back
                };
                match units.next(&text, offset, unit, dir) {
                    Some(r) => {
                        let s = slice(&text, &r);
                        (r.start, s, false)
                    }
                    None => (
                        offset,
                        if dir == Dir::Fwd {
                            t(M::ReviewBottom).to_owned()
                        } else {
                            t(M::ReviewTop).to_owned()
                        },
                        true,
                    ),
                }
            }
        };
        let spoken = self.review_voice(mv, boundary, rep, &said);
        self.say(
            if spoken.is_empty() {
                t(M::WordBlank)
            } else {
                &spoken
            },
            fx,
        );
        self.set_cursor(ReviewCursor {
            nav: cur.nav,
            pos: ReviewPos::Object {
                offset: new_offset,
                text_line: None,
            },
        });
        if secret {
            self.braille_review_items(&[], true, fx);
        } else {
            self.braille_review_items(&[Item::Text(said.clone())], false, fx);
        }
        Step::Done
    }

    /// One flat move over the lazy document model (Document kind or Screen over Document).
    #[allow(clippy::too_many_arguments)]
    fn exec_flat_doc(
        &mut self,
        mut model: DocModel,
        cur: ReviewCursor,
        mv: FlatMove,
        rep: u8,
        fx: &mut ReaderEffects,
    ) -> Step {
        let live_rev = model.live_revision();
        let changed = live_rev != model.seen_rev;
        if changed {
            model.adopt_revision();
        }
        self.review.doc = Some(model.clone());
        let kind = cur.kind();
        let oldp = match cur.pos {
            ReviewPos::Document(Some(p)) | ReviewPos::Screen(Some(p)) => Some(p),
            ReviewPos::Object { .. } | ReviewPos::Screen(_) | ReviewPos::Document(_) => None,
        };
        let pos = oldp
            .and_then(|p| {
                if p.model == model.model && !changed {
                    Some(p)
                } else if matches!(p.anchor.node, ZoneTarget::Doc { doc, .. } if doc == model.doc) {
                    model.reanchor(&p.anchor, p.line)
                } else {
                    None
                }
            })
            .or_else(|| self.doc_anchor_pos(&model, cur.nav));
        let Some(pos) = pos else {
            self.say(t(M::WordBlank), fx);
            return Step::Done;
        };
        let out = doc_step(&model, &pos, mv, &SimpleUnits);
        let text = self.review_voice(mv, out.boundary, rep, &out.said);
        let notice = if out.boundary {
            None
        } else {
            model
                .line_data(out.pos.line)
                .and_then(|l| self.indent_for_focus(crate::feedback::IndentSource::Review, &l.text))
        };
        self.say_with_indent(notice, &text, fx);
        let nav = if out.boundary {
            cur.nav
        } else {
            ReviewNode::from(out.pos.anchor.node)
        };
        let pos = match kind {
            ReviewKind::Document => ReviewPos::Document(Some(out.pos)),
            ReviewKind::Screen => ReviewPos::Screen(Some(out.pos)),
            ReviewKind::Object => ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
        };
        self.set_cursor(ReviewCursor { nav, pos });
        self.braille_review_current(fx);
        Step::Done
    }

    // ---- executing ---------------------------------------------------------------------------

    fn exec_inner(
        &mut self,
        rc: RCmd,
        rep: u8,
        attempts: u8,
        now: Instant,
        fx: &mut ReaderEffects,
    ) -> Step {
        let attempts = if self.budget_spent(now) {
            attempts.max(self.review.limits.nav_suspensions)
        } else {
            attempts
        };
        match rc {
            RCmd::Toggle => {
                if matches!(self.mode, Mode::Review { .. }) {
                    self.abandon_pending();
                    self.on_mode(ModeMsg::ExitReview, fx);
                    self.say(t(M::ReviewOff), fx);
                } else if self.cursor_or_enter(fx).is_some() {
                    self.say(t(M::ReviewOn), fx);
                }
                Step::Done
            }
            RCmd::SimpleToggle => {
                self.review.simple = !self.review.simple;
                let t = if self.review.simple {
                    t(M::ReviewSimpleOn)
                } else {
                    t(M::ReviewSimpleOff)
                };
                self.say(t, fx);
                Step::Done
            }
            RCmd::FocusFollowsToggle => {
                self.follow_toggle(false, fx);
                Step::Done
            }
            RCmd::CaretFollowsToggle => {
                self.follow_toggle(true, fx);
                Step::Done
            }
            RCmd::ToFocus => {
                self.exec_to_focus(fx);
                Step::Done
            }
            RCmd::MoveFocus => self.exec_move_focus(rep, fx),
            RCmd::Activate => self.exec_act(ActStage::Activate, fx),
            RCmd::StatusBar => self.exec_status_bar(rep, attempts, fx),
            RCmd::Where => self.exec_where(rep, fx),
            RCmd::CaretWhere => self.exec_caret_where(rep, fx),
            RCmd::CopyMark => self.exec_copy_mark(fx),
            RCmd::ToMark => self.exec_to_mark(rep, attempts, now, fx),
            RCmd::Copy => self.exec_copy(fx),
            RCmd::Selection(end) => self.exec_selection(end, rep, attempts, now, fx),
            RCmd::Surface(next) => self.exec_surface(next, attempts, fx),
            RCmd::ReadWindow => self.exec_read_window(attempts, now, fx),
            RCmd::ObjCurrent => {
                let Some(cur) = self.cursor_or_enter(fx) else {
                    return Step::Done;
                };
                if cur.nav.is_desktop() {
                    let text = t(M::ReviewDesktop);
                    let said = if rep >= 2 {
                        self.review_spell(text)
                    } else {
                        text.to_owned()
                    };
                    self.say(&said, fx);
                    return Step::Done;
                }
                if let ReviewNode::Doc { doc, node } = cur.nav {
                    if self.doc_ref_for(cur.nav).is_some() {
                        return self.speak_doc_node(doc, node, rep, fx);
                    }
                    return self.doc_lost(&cur, fx);
                }
                let Some(nav) = self.live_nav_or_say(&cur, fx) else {
                    return Step::Done;
                };
                self.speak_object(nav, rep, attempts, fx)
            }
            RCmd::Obj(mv) => self.exec_obj(mv, attempts, fx),
            RCmd::ModeSwitch(next) => self.exec_mode_switch(next, rep, attempts, now, fx),
            RCmd::Flat(mv) => self.exec_flat(mv, rep, attempts, now, fx),
            RCmd::SayAll => self.exec_say_all(attempts, now, fx),
        }
    }

    /// `review.focus_follows_toggle` / `review.caret_follows_toggle`: flip the effective
    /// setting, announce the new state governed by `report.review_follows` (ADR-0035 2.5).
    fn follow_toggle(&mut self, caret: bool, fx: &mut ReaderEffects) {
        let v = if caret {
            !self.cmd.effective.review.caret_follows
        } else {
            !self.cmd.effective.review.focus_follows
        };
        let change = if caret {
            crate::commands::profiles::Change::ReviewCaretFollows(v)
        } else {
            crate::commands::profiles::Change::ReviewFocusFollows(v)
        };
        let Some(note) = self.apply_change(&change, fx) else {
            return;
        };
        self.cmd.republish();
        if !self.cmd.effective.report.review_follows {
            return;
        }
        // Announce the effective value after profiles apply (a held edit stays at the old
        // value) and say which target changed / overrides it, like every other toggle (S2).
        let effective = if caret {
            self.cmd.effective.review.caret_follows
        } else {
            self.cmd.effective.review.focus_follows
        };
        let full = match (caret, effective) {
            (true, true) => M::ReviewFollowsCaretOn,
            (true, false) => M::ReviewFollowsCaretOff,
            (false, true) => M::ReviewFollowsFocusOn,
            (false, false) => M::ReviewFollowsFocusOff,
        };
        let brief = if effective { M::StateOn } else { M::StateOff };
        self.confirm_noted(t(full), t(brief), &note, fx);
    }

    fn exit_lost(&mut self, fx: &mut ReaderEffects) {
        self.say(t(M::ReviewPositionLost), fx);
        self.on_mode(ModeMsg::ExitReview, fx);
    }

    fn nav_suspend(&mut self, op: NavOp) -> Step {
        let req = NavReqId(self.review.id());
        Step::Suspend {
            what: What::Nav(req),
            effect: Box::new(ReaderEffect::ReviewNav { req, op }),
            wait: super::INTERACTIVE,
        }
    }

    /// Speak the object `k` as focus does; suspend when the mirror cannot give it.
    /// Speak a review destination after a validated `JumpTo` (ADR-0036 §4.1): the same wording
    /// as moving the review cursor there. Used by `browse.coverage_alternative` and the coverage
    /// chooser's `ChooserEffect::JumpTo`.
    pub(crate) fn speak_jump_destination(&mut self, node: ReviewNode, fx: &mut ReaderEffects) {
        match node {
            ReviewNode::Desktop => {
                self.say(t(M::ReviewDesktop), fx);
            }
            ReviewNode::Doc { doc, node } => {
                let _ = self.speak_doc_node(doc, node, 1, fx);
            }
            ReviewNode::Node(k) => {
                let _ = self.speak_object(k, 1, 1, fx);
            }
        }
    }

    fn speak_object(&mut self, k: NodeKey, rep: u8, attempts: u8, fx: &mut ReaderEffects) -> Step {
        match self.dir.view(k) {
            Lookup::Hit(v) => {
                let epoch = self.epoch.current();
                if rep >= 2 {
                    let entry = crate::present::entry_of(&v.snap);
                    let name = entry.name.as_deref().unwrap_or("");
                    if name.is_empty() {
                        let web = self.snap_is_web(&v.snap);
                        self.say(&msg!(InfoNoName, role = zone::role_word(&v.snap, web)), fx);
                    } else {
                        let spelled = self.review_spell(name);
                        self.say(&spelled, fx);
                    }
                    return Step::Done;
                }
                let id = self.utt_id();
                let u = self
                    .build_focus(PresentContext::Focus, &v.snap, id, epoch, false)
                    .utterance;
                let mut u = u;
                u.may_refine |= v.aged || !v.stale.is_empty();
                fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
                let snap = Arc::clone(&v.snap);
                self.braille_review_object_snap(&snap, k, fx);
                fx.push(ReaderEffect::Demand {
                    node: k,
                    why: gorca_mirror::fill::DemandWhy::NavStep,
                    outcome: gorca_mirror::fill::DemandOutcome::Hit,
                });
                Step::Done
            }
            Lookup::Miss => {
                if attempts >= self.review.limits.nav_suspensions {
                    self.say(t(M::ReviewNotResponding), fx);
                    Step::Done
                } else {
                    self.nav_suspend(NavOp::Node { node: k })
                }
            }
            Lookup::Gone => {
                self.say(t(M::ReviewObjectGone), fx);
                Step::Done
            }
        }
    }

    fn exec_obj(&mut self, mv: NavMove, attempts: u8, fx: &mut ReaderEffects) -> Step {
        let Some(cur) = self.cursor_or_enter(fx) else {
            return Step::Done;
        };
        match super::desktop::step(&self.dir, cur.nav, mv) {
            DesktopStep::Done(target) => return self.desktop_target(target, mv, attempts, fx),
            DesktopStep::Fallthrough => {}
        }
        if self.nav_joined_doc(cur.nav) {
            if cur.nav.is_doc() && self.doc_ref_for(cur.nav).is_none() {
                return self.doc_lost(&cur, fx);
            }
            let limits = self.review.limits;
            let simple = self.review.simple;
            let buttons = self.vact_avail().buttons;
            let res = self.web_parts().map(|(docs, join)| {
                WalkCtx {
                    dir: &*self.dir,
                    docs,
                    join,
                    simple,
                    buttons,
                    limits,
                }
                .step(cur.nav, mv)
            });
            return match res {
                Some(DocStep::Found(target)) => {
                    self.move_nav_node(target);
                    match target {
                        ReviewNode::Doc { doc, node } => {
                            if self.doc_ref_for(target).is_some() {
                                self.speak_doc_node(doc, node, 1, fx)
                            } else {
                                let cur = self.cursor().unwrap_or(cur);
                                self.doc_lost(&cur, fx)
                            }
                        }
                        ReviewNode::Node(k) => self.speak_object(k, 1, attempts, fx),
                        ReviewNode::Desktop => {
                            self.say(t(M::ReviewUnavailable), fx);
                            Step::Done
                        }
                    }
                }
                Some(DocStep::Empty) | None => {
                    self.say(mv.empty_text(), fx);
                    Step::Done
                }
                Some(DocStep::Stop(super::objnav::Stop::Miss(op))) => {
                    if attempts >= limits.nav_suspensions {
                        self.say(t(M::ReviewNotResponding), fx);
                        Step::Done
                    } else {
                        self.nav_suspend(op)
                    }
                }
                Some(DocStep::Stop(super::objnav::Stop::Cap(_))) => {
                    self.review.counters.objnav_visit_cap += 1;
                    self.say(mv.empty_text(), fx);
                    Step::Done
                }
            };
        }
        let Some(nav) = self.live_nav_or_say(&cur, fx) else {
            return Step::Done;
        };
        let limits = self.review.limits;
        let result = if attempts >= limits.nav_suspensions {
            self.review.counters.objnav_degraded += 1;
            match step_degraded(&*self.dir, nav, mv, limits) {
                StepResult::Empty | StepResult::Stop(_) => {
                    self.say(t(M::ReviewNotResponding), fx);
                    return Step::Done;
                }
                found @ StepResult::Found(_) => found,
            }
        } else {
            step(&*self.dir, nav, mv, self.review.simple, limits)
        };
        match result {
            StepResult::Found(k) => {
                self.move_nav(k);
                self.speak_object(k, 1, attempts, fx)
            }
            StepResult::Empty => {
                self.say(mv.empty_text(), fx);
                Step::Done
            }
            StepResult::Stop(objnav_stop) => match objnav_stop {
                super::objnav::Stop::Miss(op) => self.nav_suspend(op),
                super::objnav::Stop::Cap(_) => {
                    self.review.counters.objnav_visit_cap += 1;
                    self.say(mv.empty_text(), fx);
                    Step::Done
                }
            },
        }
    }

    /// Speak where a desktop-aware object move landed (ADR-0035 2.6).
    fn desktop_target(
        &mut self,
        target: Option<ReviewNode>,
        mv: NavMove,
        attempts: u8,
        fx: &mut ReaderEffects,
    ) -> Step {
        match target {
            None => {
                self.say(mv.empty_text(), fx);
                Step::Done
            }
            Some(ReviewNode::Desktop) => {
                self.set_cursor(ReviewCursor::at(ReviewNode::Desktop, ReviewKind::Object));
                self.say(t(M::ReviewDesktop), fx);
                Step::Done
            }
            Some(ReviewNode::Node(k)) => {
                self.move_nav_node(ReviewNode::Node(k));
                self.speak_object(k, 1, attempts, fx)
            }
            Some(ReviewNode::Doc { doc, node }) => {
                self.move_nav_node(ReviewNode::Doc { doc, node });
                if self.doc_ref_for(ReviewNode::Doc { doc, node }).is_some() {
                    self.speak_doc_node(doc, node, 1, fx)
                } else {
                    let cur = self.cursor().unwrap_or(ReviewCursor::at(
                        ReviewNode::Doc { doc, node },
                        ReviewKind::Object,
                    ));
                    self.doc_lost(&cur, fx)
                }
            }
        }
    }

    // ---- surfaces and models ----------------------------------------------------------------

    /// The surface that contains `nav` (ADR-0006 6.2), from the mirror alone.
    fn surface_of(&self, nav: NodeKey) -> Result<NodeKey, NavOp> {
        let mut cur = nav;
        let mut top_below_app = nav;
        for _ in 0..64 {
            let v = match self.dir.view(cur) {
                Lookup::Hit(v) => v,
                Lookup::Miss | Lookup::Gone => return Err(NavOp::Ancestry { node: nav }),
            };
            let parent_menubar = v.snap.parent().is_some_and(
                |p| matches!(self.dir.view(p), Lookup::Hit(pv) if entry_of(&pv.snap).sem.role == SemRole::Menubar),
            );
            let app_root = is_app_root(&v.snap);
            if is_surface_role(&v.snap, parent_menubar) || app_root {
                // For the Shell and other windowless trees, the container below the root.
                return Ok(if app_root { top_below_app } else { cur });
            }
            top_below_app = cur;
            match v.snap.parent() {
                Some(p) if v.snap.have().contains(PropMask::PARENT) => cur = p,
                Some(_) | None => {
                    return if v.snap.have().contains(PropMask::PARENT) {
                        Ok(cur)
                    } else {
                        Err(NavOp::Ancestry { node: nav })
                    };
                }
            }
        }
        Ok(top_below_app)
    }

    fn pick_model(&self, nav: NodeKey) -> Pick {
        // A terminal's model is true only while the tracked screen has the generation it was
        // built from (`term_review_model`); it has no zones to check, so served from here it
        // would stay "valid" for ever.
        let serves = |m: &Arc<LineModel>| {
            m.source != LineSource::Terminal
                && m.app == nav.app
                && (m.surface == nav || m.contains_node(nav))
        };
        if let Some(m) = self.review.cur.as_ref().filter(|m| serves(m)) {
            return Pick::Ready(Arc::clone(m), true);
        }
        if let Some(m) = self.review.prev.as_ref().filter(|m| serves(m)) {
            return Pick::Ready(Arc::clone(m), false);
        }
        match self.surface_of(nav) {
            Ok(s) => {
                let of_surface =
                    |m: &&Arc<LineModel>| m.surface == s && m.source != LineSource::Terminal;
                if let Some(m) = self.review.cur.as_ref().filter(of_surface) {
                    return Pick::Ready(Arc::clone(m), true);
                }
                if let Some(m) = self.review.prev.as_ref().filter(of_surface) {
                    return Pick::Ready(Arc::clone(m), false);
                }
                if matches!(self.dir.view(s), Lookup::Gone) {
                    return Pick::Gone;
                }
                Pick::Build(s)
            }
            Err(op) => Pick::Ancestry(op),
        }
    }

    /// Wait for the terminal's screen read (`review_term_replied` resumes the step).
    fn term_wait(&mut self) -> Step {
        Step::Suspend {
            what: What::Term,
            effect: Box::new(ReaderEffect::ArmTimer(self.now + TERM_WAIT + GRACE)),
            wait: TERM_WAIT,
        }
    }

    /// The terminal's extension took an answer to a screen read: a review step that waited for it
    /// goes on.
    pub(crate) fn review_term_replied(&mut self, fx: &mut ReaderEffects) {
        let Some(p) = self.take_pending(|w| w == What::Term) else {
            self.review_term_answered(fx);
            return;
        };
        let now = self.now;
        self.resume(p, None, now, fx);
    }

    /// A terminal review key spoke from the held screen while the screen was being read again:
    /// when the answer comes, the spoken line is checked against it (RV-1).
    pub(crate) fn review_term_answered(&mut self, fx: &mut ReaderEffects) {
        if matches!(self.review.op, OpState::Idle) {
            self.term_review_refresh(fx);
        }
    }

    fn build_suspend(
        &mut self,
        surface: NodeKey,
        prev: Option<Arc<LineModel>>,
        dirty: Option<Arc<[NodeKey]>>,
    ) -> Step {
        let build = BuildId(self.review.id());
        self.review.counters.review_builds += 1;
        Step::Suspend {
            what: What::Build(build),
            effect: Box::new(ReaderEffect::ReviewBuild(BuildRequest {
                build,
                surface,
                prev,
                dirty,
                interactive: true,
            })),
            wait: BUILD_WAIT,
        }
    }

    /// The position of `cur` in `m`: kept, re-anchored (RA-1) or anchored at the navigator.
    fn flat_pos(&self, m: &LineModel, cur: &ReviewCursor) -> Option<FlatPos> {
        match cur.pos {
            ReviewPos::Screen(Some(p)) | ReviewPos::Document(Some(p)) => {
                if p.model == m.id {
                    return Some(p);
                }
                if m.source == LineSource::Terminal {
                    if let Some(Carried::At(q)) = carry_terminal(None, m, &p.anchor, p.offset, None)
                    {
                        return Some(q);
                    }
                } else if let Some(q) =
                    reanchor(m, p.anchor).or_else(|| nearest_line(m, p.anchor.y_mid))
                {
                    return Some(q);
                }
            }
            ReviewPos::Object { .. } | ReviewPos::Screen(None) | ReviewPos::Document(None) => {}
        }
        // A terminal starts at the line the caret is on.
        if m.source == LineSource::Terminal
            && let Some(l) = m.focus_line
            && let Some(p) = pos_at(m, l, 0, 0)
        {
            return Some(p);
        }
        self.anchor_for_nav(m, cur.nav)
            .or_else(|| pos_at(m, 0, 0, 0))
    }

    fn exec_flat(
        &mut self,
        mv: FlatMove,
        rep: u8,
        attempts: u8,
        now: Instant,
        fx: &mut ReaderEffects,
    ) -> Step {
        let Some(cur) = self.cursor_or_enter(fx) else {
            return Step::Done;
        };
        if cur.kind() == ReviewKind::Object {
            match cur.nav {
                ReviewNode::Doc { doc, node } => {
                    if self.doc_ref_for(cur.nav).is_none() {
                        return self.doc_lost(&cur, fx);
                    }
                    let offset = match cur.pos {
                        ReviewPos::Object { offset, .. } => offset,
                        ReviewPos::Screen(_) | ReviewPos::Document(_) => 0,
                    };
                    return self.exec_object_text_doc(&cur, doc, node, offset, mv, rep, fx);
                }
                ReviewNode::Node(_) => {
                    let Some(nav) = self.live_nav_or_say(&cur, fx) else {
                        return Step::Done;
                    };
                    let cur = if cur.nav.node() == Some(nav) {
                        cur
                    } else {
                        ReviewCursor {
                            nav: ReviewNode::Node(nav),
                            ..cur
                        }
                    };
                    let (offset, text_line) = match cur.pos {
                        ReviewPos::Object { offset, text_line } => (offset, text_line),
                        ReviewPos::Screen(_) | ReviewPos::Document(_) => (0, None),
                    };
                    return self
                        .exec_object_text(&cur, nav, offset, text_line, mv, rep, attempts, fx);
                }
                ReviewNode::Desktop => {
                    self.say(t(M::ReviewUnavailable), fx);
                    return Step::Done;
                }
            }
        }
        // Document kind, and Screen over a surface with a live document mirror (ADR-0035 2.2):
        // lazy lines over the `WebDoc`, zero IPC, validity by revision equality.
        if cur.kind() == ReviewKind::Document || self.doc_ref_for(cur.nav).is_some() {
            if let Some(model) = self.doc_source_model(cur.nav) {
                return self.exec_flat_doc(model, cur, mv, rep, fx);
            }
            if cur.kind() == ReviewKind::Document || cur.nav.is_doc() {
                return self.doc_lost(&cur, fx);
            }
        }
        if cur.nav.is_doc() {
            return self.doc_lost(&cur, fx);
        }
        let Some(nav) = self.live_nav_or_say(&cur, fx) else {
            return Step::Done;
        };
        match cur.pos {
            ReviewPos::Object { .. } => unreachable!("object review handled above"),
            ReviewPos::Document(_) => {
                self.set_cursor(ReviewCursor::at(cur.nav, ReviewKind::Object));
                return self.speak_object(nav, rep, attempts, fx);
            }
            ReviewPos::Screen(_) => {}
        }
        // A terminal's screen is held by its extension: no build, no IPC (ADR-0006 LS-1). When
        // that screen may be missing output (events lost, or the application's events are being
        // dropped because it is not the protected one) or the terminal is not tracked at all, it
        // is read first and the step waits for it, once.
        // With a held screen the key speaks from it at once and the read it started corrects
        // the line afterwards if it was wrong (ADR-0018, ADR-0001 R3); only a terminal with no
        // screen at all is waited for.
        let mut speak_first = false;
        if attempts == 0 {
            if let Some(snap) = self.term_untracked_focus(nav) {
                self.term_adopt(&snap, fx);
                return self.term_wait();
            }
            if self.term_review_untrusted(nav, fx) {
                if self.term_snapshot(nav).is_none() {
                    return self.term_wait();
                }
                speak_first = true;
            }
        }
        let picked = match self.term_review_model(nav, now, fx) {
            Some(m) => Pick::Ready(m, true),
            None => self.pick_model(nav),
        };
        // Installing a rebuilt screen carried the cursor over: read it again.
        let cur = self.cursor().unwrap_or(cur);
        let (model, is_cur) = match picked {
            Pick::Ready(m, c) => (m, c),
            Pick::Build(s) => {
                if attempts >= self.review.limits.nav_suspensions {
                    self.say(t(M::ReviewUnavailable), fx);
                    return Step::Done;
                }
                return self.build_suspend(s, None, None);
            }
            Pick::Ancestry(op) => {
                if attempts >= self.review.limits.nav_suspensions {
                    self.say(t(M::ReviewUnavailable), fx);
                    return Step::Done;
                }
                return self.nav_suspend(op);
            }
            Pick::Gone => {
                self.review.counters.review_surface_gone += 1;
                self.on_mode(ModeMsg::ExitReview, fx);
                return Step::Done;
            }
        };
        let Some(handle) = self.dir.handle(model.app) else {
            self.review.counters.review_surface_gone += 1;
            self.on_mode(ModeMsg::ExitReview, fx);
            return Step::Done;
        };
        if model.source == LineSource::Terminal
            && let ReviewPos::Screen(Some(p)) = cur.pos
            && let Some(held) = self.review.held.clone()
            && held.id == p.model
            && held.surface == model.surface
        {
            self.exec_held(&held, &model, &cur, p, mv, rep, fx);
            return Step::Done;
        }
        // Validity on every step: O(1) when nothing was written, O(nodes) lock-free reads else.
        let checked = if is_cur { self.review.checked_rev } else { 0 };
        let (verdict, rev) = validity(&model, &handle, checked);
        if is_cur {
            self.review.checked_rev = rev;
        }
        let Some(pos) = self.flat_pos(&model, &cur) else {
            self.say(t(M::WordBlank), fx);
            return Step::Done;
        };
        let out = if model.source == LineSource::Terminal {
            flat_step(&model, &pos, mv, &self.term_units())
        } else {
            flat_step(&model, &pos, mv, &SimpleUnits)
        };
        if let Validity::Dirty(dirty) = &verdict {
            let target: SmallVec<[NodeKey; 8]> = model
                .line_zones(out.pos.line as usize)
                .iter()
                .filter_map(|z| z.node.node())
                .collect();
            let on_target = target.iter().any(|n| dirty.contains(n));
            let many = dirty.len() * 100 > model.checks.len() * DIRTY_FULL_PERCENT;
            let list: Arc<[NodeKey]> = Arc::from(dirty.as_slice());
            // VD-3 wins over VD-2: when most of the surface changed (a flood, a page switch) the
            // old model is spoken from and rebuilt in the background.
            if on_target && !many && attempts == 0 {
                // VD-2: the line to read is not true any more; wait for the refresh.
                let d = if many { None } else { Some(list) };
                return self.build_suspend(model.surface, Some(Arc::clone(&model)), d);
            }
            if on_target {
                self.review.counters.review_stale_spoken += 1;
            }
            let d = if many { None } else { Some(list) };
            self.background_refresh(&model, d, now, fx);
        }
        // Cached plaintext of a zone that became secret or was evicted/tombstoned is never
        // spoken (R9-M1): drop the model so the next step rebuilds instead of reusing it.
        if !out.boundary && self.line_secret_or_gone_now(&model, out.pos.line as usize) {
            if self.review.cur.as_ref().is_some_and(|m| m.id == model.id) {
                self.review.cur = None;
            }
            if self.review.prev.as_ref().is_some_and(|m| m.id == model.id) {
                self.review.prev = None;
            }
            if self.review.held.as_ref().is_some_and(|m| m.id == model.id) {
                self.review.held = None;
            }
            self.say(t(M::WordBlank), fx);
            return Step::Done;
        }
        // Speak: every unit is named like text read from a document, in the current language and
        // at the current level; a character is always named, punctuation included.
        let mut text = self.review_voice(mv, out.boundary, rep, &out.said);
        if out.boundary
            && out.said == t(M::ReviewBottom)
            && matches!(model.completeness, Completeness::Truncated(_))
        {
            t(M::ReviewBottomTruncated).clone_into(&mut text);
        }
        let notice = if out.boundary {
            None
        } else {
            model
                .lines
                .get(out.pos.line as usize)
                .and_then(|l| self.indent_for_focus(crate::feedback::IndentSource::Review, &l.text))
        };
        self.say_with_indent(notice, &text, fx);
        if out.boundary {
            self.set_cursor(ReviewCursor {
                nav: cur.nav,
                pos: ReviewPos::Screen(Some(pos)),
            });
        } else {
            // RC-2: the navigator follows what was just read.
            let node = model
                .zones
                .get(zone_global(&model, &out.pos))
                .map_or_else(|| ReviewNode::Node(nav), |z| ReviewNode::from(z.node));
            self.set_cursor(ReviewCursor {
                nav: node,
                pos: ReviewPos::Screen(Some(out.pos)),
            });
        }
        self.braille_review_current(fx);
        // RR-1: geometry changes without events (scroll, resize) are caught after the fact.
        self.maybe_revalidate(&model, &out.pos, is_cur, now, fx);
        if speak_first && let Some(l) = model.lines.get(out.pos.line as usize) {
            // RV-1: the screen is being read again; a different line gets corrected.
            self.review.rr_check = Some(RrCheck {
                model: model.id,
                anchor: out.pos.anchor,
                text: Arc::clone(&l.text),
                epoch: self.epoch.current(),
            });
        }
        Step::Done
    }

    /// A terminal cursor on a line that scrolled off the screen (ADR-0018): word and character
    /// moves go on reading the line it was on; anything that leaves the line lands on the top
    /// row of the screen and says so.
    #[allow(clippy::too_many_arguments)]
    fn exec_held(
        &mut self,
        held: &Arc<LineModel>,
        screen: &Arc<LineModel>,
        cur: &ReviewCursor,
        p: FlatPos,
        mv: FlatMove,
        rep: u8,
        fx: &mut ReaderEffects,
    ) {
        let intra = !matches!(
            mv,
            FlatMove::PrevLine
                | FlatMove::NextLine
                | FlatMove::Top
                | FlatMove::Bottom
                | FlatMove::PrevPage
                | FlatMove::NextPage
                | FlatMove::Above
                | FlatMove::Below
        );
        if intra {
            let out = flat_step(held, &p, mv, &self.term_units());
            if !out.boundary && self.line_secret_or_gone_now(held, out.pos.line as usize) {
                self.review.held = None;
                if self.review.cur.as_ref().is_some_and(|m| m.id == held.id) {
                    self.review.cur = None;
                }
                self.say(t(M::WordBlank), fx);
                return;
            }
            if !out.boundary {
                let text = self.review_voice(mv, false, rep, &out.said);
                let notice = held.lines.get(out.pos.line as usize).and_then(|l| {
                    self.indent_for_focus(crate::feedback::IndentSource::Review, &l.text)
                });
                self.say_with_indent(notice, &text, fx);
                self.set_cursor(ReviewCursor {
                    nav: cur.nav,
                    pos: ReviewPos::Screen(Some(out.pos)),
                });
                self.braille_review_model_line(
                    held,
                    out.pos.line,
                    Reader::flat_cursor_scalar(held, &out.pos),
                    None,
                    fx,
                );
                return;
            }
        }
        self.review.held = None;
        let Some(top) = pos_at(screen, 0, 0, 0) else {
            self.say(t(M::WordBlank), fx);
            return;
        };
        let (pos, said, scrolled) = match mv {
            FlatMove::Top | FlatMove::Bottom => {
                let o = flat_step(screen, &top, mv, &self.term_units());
                (o.pos, o.said, false)
            }
            FlatMove::PrevLine
            | FlatMove::CurLine
            | FlatMove::NextLine
            | FlatMove::PrevWord
            | FlatMove::CurWord
            | FlatMove::NextWord
            | FlatMove::PrevChar
            | FlatMove::CurChar
            | FlatMove::NextChar
            | FlatMove::StartOfLine
            | FlatMove::EndOfLine
            | FlatMove::PrevPage
            | FlatMove::NextPage
            | FlatMove::Above
            | FlatMove::Below => (top, line_text(screen, 0), true),
        };
        let line = self.review_voice(FlatMove::CurLine, false, rep, &said);
        let text = if scrolled {
            format!("{}, {line}", t(M::ReviewScrolled))
        } else {
            line
        };
        let notice = screen
            .lines
            .get(pos.line as usize)
            .and_then(|l| self.indent_for_focus(crate::feedback::IndentSource::Review, &l.text));
        self.say_with_indent(notice, &text, fx);
        self.set_cursor(ReviewCursor {
            nav: cur.nav,
            pos: ReviewPos::Screen(Some(pos)),
        });
        self.braille_review_model_line(
            screen,
            pos.line,
            Reader::flat_cursor_scalar(screen, &pos),
            None,
            fx,
        );
    }

    fn background_refresh(
        &mut self,
        model: &Arc<LineModel>,
        dirty: Option<Arc<[NodeKey]>>,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        if let Some((_, at)) = self.review.bg_build
            && now.saturating_duration_since(at) < Duration::from_secs(2)
        {
            return;
        }
        let build = BuildId(self.review.id());
        self.review.bg_build = Some((build, now));
        self.review.counters.review_builds += 1;
        fx.push(ReaderEffect::ReviewBuild(BuildRequest {
            build,
            surface: model.surface,
            prev: Some(Arc::clone(model)),
            dirty,
            interactive: false,
        }));
    }

    fn maybe_revalidate(
        &mut self,
        model: &Arc<LineModel>,
        pos: &FlatPos,
        is_cur: bool,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        if !is_cur || model.source == LineSource::Terminal {
            return;
        }
        let line = pos.line;
        let due = self
            .review
            .validated_at
            .is_none_or(|at| now.saturating_duration_since(at) > self.review.geometry_ttl);
        if !due {
            return;
        }
        self.review.validated_at = Some(now);
        // One probe per node, with the extents the model recorded for the *node* (a text zone's
        // own rectangle is its line's), compared by the task with a fresh read (F-5).
        let mut probe: Vec<ProbeItem> = Vec::new();
        for z in model.line_zones(line as usize) {
            let Some(node) = z.node.node() else {
                continue;
            };
            if probe.len() >= 8 || probe.iter().any(|p| p.node == node) {
                continue;
            }
            probe.push(ProbeItem {
                node,
                rect: model.node_rect(node),
                lines: model.texts.get(&node).cloned(),
            });
        }
        if probe.is_empty() {
            return;
        }
        // What was just spoken, to correct it if the content turns out to be different (F-4).
        self.review.rr_check = Some(RrCheck {
            model: model.id,
            anchor: pos.anchor,
            text: Arc::clone(&model.lines[line as usize].text),
            epoch: self.epoch.current(),
        });
        fx.push(ReaderEffect::ReviewRevalidate {
            model: model.id,
            app: model.app,
            probe,
            clip: model.clip,
        });
    }

    fn review_revalidated(
        &mut self,
        model: ModelId,
        verdict: &RrVerdict,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        let Some(cur) = self.review.cur.clone().filter(|m| m.id == model) else {
            return;
        };
        match verdict {
            RrVerdict::Same | RrVerdict::Failed => {
                self.review.validated_at = Some(now);
                self.review.rr_check = None;
            }
            RrVerdict::Changed { .. } => {
                // The fresh extents are in the mirror: the next validity check finds the model
                // dirty. Read the text again in the background.
                self.review.bg_build = None;
                self.background_refresh(&cur, None, now, fx);
            }
        }
    }

    fn on_built(
        &mut self,
        build: BuildId,
        result: Result<Arc<LineModel>, super::build::BuildError>,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        let waiting =
            matches!(&self.review.op, OpState::Pending(p) if p.what == What::Build(build));
        if matches!(self.review.bg_build, Some((b, _)) if b == build) {
            self.review.bg_build = None;
        }
        let model = match result {
            Ok(m) => m,
            Err(e) => {
                self.review.counters.review_build_failed += 1;
                self.find_on_review_build_failed(build, fx);
                if waiting && let Some(p) = self.take_pending(|_| true) {
                    // The pending operation is abandoned: its switch target and announcement must
                    // not leak into the queued keys or the next unrelated step (R7 M2).
                    self.clear_pending_switch();
                    let text = match e {
                        super::build::BuildError::Hung | super::build::BuildError::Refused => {
                            t(M::ReviewNotResponding)
                        }
                        super::build::BuildError::Gone | super::build::BuildError::Internal => {
                            t(M::ReviewUnavailable)
                        }
                    };
                    self.say(text, fx);
                    self.finish_queue(p.queued, now, fx);
                }
                return;
            }
        };
        self.install_model(&model, now, fx);
        self.find_on_review_built(build, fx);
        if waiting && let Some(p) = self.take_pending(|_| true) {
            if self.superseded(&p) {
                self.clear_pending_switch();
                return;
            }
            self.exec(p.cmd, p.rep, p.attempts, p.queued, now, fx);
        }
    }

    /// RR-1 / RV-1: the line just spoken was read from a model that turned out to be out of date;
    /// when its text now differs and the user has not moved on, say the corrected line.
    fn correct_spoken_line(&mut self, model: &Arc<LineModel>, fx: &mut ReaderEffects) {
        let Some(chk) = self.review.rr_check.clone() else {
            return;
        };
        if chk.model == model.id || self.epoch.current() != chk.epoch {
            if self.epoch.current() != chk.epoch {
                self.review.rr_check = None;
            }
            return;
        }
        self.review.rr_check = None;
        if !matches!(chk.anchor.node, ZoneTarget::Node(n) if n.app == model.app) {
            return;
        }
        // A terminal is corrected from where its cursor went (`carry_terminal_cursor`), so the
        // line spoken and the cursor never disagree.
        let found = if model.source == LineSource::Terminal {
            match self.cursor().map(|c| c.pos) {
                Some(ReviewPos::Screen(Some(p))) if p.model == model.id => Some(p),
                Some(ReviewPos::Screen(_) | ReviewPos::Object { .. } | ReviewPos::Document(_))
                | None => None,
            }
        } else {
            reanchor(model, chk.anchor).or_else(|| nearest_line(model, chk.anchor.y_mid))
        };
        let Some(p) = found else {
            return;
        };
        let now_text = line_text(model, p.line);
        if now_text.as_str() != &*chk.text {
            self.review.counters.review_corrections += 1;
            let said = self.review_voice(FlatMove::CurLine, false, 1, &now_text);
            self.say(&said, fx);
        }
    }

    /// Make `model` the model of its surface and carry the cursor over (RA-1).
    pub(super) fn install_model(
        &mut self,
        model: &Arc<LineModel>,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        let same_surface = self
            .review
            .cur
            .as_ref()
            .is_some_and(|c| c.surface == model.surface);
        // The screen the cursor was made on, for the scroll estimate of a terminal.
        let before = self.review.cur.clone().filter(|_| same_surface);
        let hint = self.review.scroll.rows_for(model.built_rev);
        if model.source == LineSource::Terminal {
            self.review.scroll = super::ScrollHint::fresh(model.built_rev >> 32);
        }
        if same_surface {
            // A refresh of the current surface replaces it.
        } else {
            self.review.prev = self.review.cur.take();
            self.review.held = None;
        }
        self.review.cur = Some(Arc::clone(model));
        self.review.checked_rev = 0;
        if model.source != LineSource::Terminal {
            self.correct_spoken_line(model, fx);
        }
        self.review.validated_at = Some(now);
        if model.completeness == Completeness::GeometryFallback
            && !self.review.told_fallback.contains(&model.surface)
        {
            self.review.told_fallback.truncate(3);
            self.review.told_fallback.push(model.surface);
            self.announce(t(M::ReviewLayoutUnavailable), fx);
        }
        if let Some(cur) = self.cursor()
            && cur.nav.node().is_some_and(|n| n.app == model.app)
            && let ReviewPos::Screen(Some(p)) = cur.pos
            && p.model != model.id
        {
            if model.source == LineSource::Terminal {
                self.carry_terminal_cursor(&cur, p, before.as_deref(), model, hint, now);
                // A line that left the screen is read from its held text: nothing to correct.
                if self.review.held.is_none() {
                    self.correct_spoken_line(model, fx);
                } else {
                    self.review.rr_check = None;
                }
                return;
            }
            let np = reanchor(model, p.anchor).or_else(|| nearest_line(model, p.anchor.y_mid));
            self.set_cursor(ReviewCursor {
                nav: cur.nav,
                pos: ReviewPos::Screen(np),
            });
        }
    }

    /// The cursor `cur` at `p` follows its line to the rebuilt screen `model` (ADR-0018): by
    /// content, keeping the offset; a line that left the screen is kept as a one-line model.
    fn carry_terminal_cursor(
        &mut self,
        cur: &ReviewCursor,
        p: FlatPos,
        before: Option<&LineModel>,
        model: &Arc<LineModel>,
        hint: Option<u32>,
        now: Instant,
    ) {
        let held = self.review.held.clone().filter(|h| h.id == p.model);
        let old = before.filter(|o| o.id == p.model);
        // A held line comes back only if its text is on the screen again.
        let back = held.is_none()
            || model
                .lines
                .iter()
                .any(|l| hash_line(&l.text) == p.anchor.line_hash);
        let carried = if back {
            carry_terminal(old, model, &p.anchor, p.offset, hint)
        } else {
            Some(Carried::Gone)
        };
        // A line spoken from a screen that may have been stale, and a re-read that shares nothing
        // with it: the screen changed under the user. The row is kept and its new line corrected.
        let carried = match carried {
            Some(Carried::Replaced) if self.review.rr_check.is_some() => {
                nearest_line(model, p.anchor.y_mid)
                    .and_then(|np| pos_at(model, np.line, 0, p.offset))
                    .map(Carried::At)
            }
            Some(Carried::Replaced) => Some(Carried::Gone),
            other => other,
        };
        let moved = match (&held, carried) {
            (_, None) => Some(None),
            (_, Some(Carried::At(np))) => {
                self.review.held = None;
                Some(Some(np))
            }
            // Still not on the screen: the cursor stays on the held line.
            (Some(_), Some(Carried::Gone | Carried::Replaced)) => None,
            (None, Some(Carried::Gone | Carried::Replaced)) => {
                let text = old
                    .and_then(|o| o.lines.get(p.line as usize))
                    .map(|l| Arc::clone(&l.text));
                match text {
                    Some(t) => {
                        let mut held = held_model(model.app, model.surface, &t, now);
                        held.mirror_backed = model.mirror_backed;
                        if let Some(flag) = old
                            .and_then(|o| o.secret_lines.as_ref())
                            .and_then(|flags| flags.get(p.line as usize).copied())
                        {
                            held.secret_lines = Some(Box::new([flag]));
                        }
                        let h = Arc::new(held);
                        let np = pos_at(&h, 0, 0, p.offset);
                        self.review.held = Some(h);
                        Some(np)
                    }
                    None => Some(nearest_line(model, p.anchor.y_mid)),
                }
            }
        };
        if let Some(np) = moved {
            self.set_cursor(ReviewCursor {
                nav: cur.nav,
                pos: ReviewPos::Screen(np),
            });
        }
    }

    /// Test probe of the state model: the line a terminal review cursor is on, the offset in
    /// it, and whether that exact text is a row of the current screen model.
    #[cfg(test)]
    pub(crate) fn review_probe(&self) -> Option<(String, u32, bool)> {
        let ReviewPos::Screen(Some(p)) = self.cursor()?.pos else {
            return None;
        };
        let cur = self.review.cur.as_ref()?;
        let m = [Some(cur), self.review.held.as_ref()]
            .into_iter()
            .flatten()
            .find(|m| m.id == p.model)?;
        if m.source != LineSource::Terminal {
            return None;
        }
        let text = m.lines.get(p.line as usize)?.text.to_string();
        let on_screen =
            cur.source == LineSource::Terminal && cur.lines.iter().any(|l| *l.text == *text);
        Some((text, p.offset, on_screen))
    }

    /// Test probe: is a review step suspended on a terminal's screen read?
    #[cfg(test)]
    pub(crate) fn review_waits_for_terminal(&self) -> bool {
        matches!(&self.review.op, OpState::Pending(p) if p.what == What::Term)
    }

    /// `text` spelled letter by letter, every character named in the current language.
    fn review_spell(&self, text: &str) -> String {
        self.text
            .verbalizer
            .spell(text, false, &self.verbalize_opts())
    }

    /// What is spoken for the unit a review move read: names it by the current language and
    /// punctuation level (a character is always named, VB-1), spells it when the command was
    /// repeated. Boundary words ("Top", "Bottom") pass untouched.
    pub(crate) fn review_voice(&self, mv: FlatMove, boundary: bool, rep: u8, said: &str) -> String {
        if boundary {
            return said.to_owned();
        }
        let o = self.verbalize_opts();
        let v = &self.text.verbalizer;
        let how = match mv {
            FlatMove::PrevChar | FlatMove::CurChar | FlatMove::NextChar => How::Char,
            FlatMove::PrevWord | FlatMove::CurWord | FlatMove::NextWord => How::Word,
            FlatMove::PrevLine
            | FlatMove::CurLine
            | FlatMove::NextLine
            | FlatMove::Top
            | FlatMove::Bottom
            | FlatMove::StartOfLine
            | FlatMove::EndOfLine
            | FlatMove::PrevPage
            | FlatMove::NextPage
            | FlatMove::Above
            | FlatMove::Below => How::Line,
        };
        let spelled = matches!(
            mv,
            FlatMove::CurLine | FlatMove::CurWord | FlatMove::CurChar
        ) && rep >= 2;
        if spelled {
            v.spell(said, rep >= 3, &o)
        } else {
            v.unit(said, how, &o)
        }
    }

    // ---- object review over the navigator's text -----------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn exec_object_text(
        &mut self,
        cur: &ReviewCursor,
        nav: NodeKey,
        offset: u32,
        text_line: Option<u32>,
        mv: FlatMove,
        rep: u8,
        attempts: u8,
        fx: &mut ReaderEffects,
    ) -> Step {
        let snap = match self.dir.view(nav) {
            Lookup::Hit(v) => v.snap,
            Lookup::Miss => {
                if attempts >= self.review.limits.nav_suspensions {
                    self.say(t(M::ReviewNotResponding), fx);
                    return Step::Done;
                }
                return self.nav_suspend(NavOp::Node { node: nav });
            }
            Lookup::Gone => {
                self.say(t(M::ReviewObjectGone), fx);
                return Step::Done;
            }
        };
        // ADR-0035 2.4: a text-bearing node that is not secret and has not failed its connector
        // uses the line window; everything else keeps the M4a flat presentation text.
        if self.review.text.as_ref().is_some_and(|m| m.node != nav) {
            self.review.text = None;
        }
        let entry = entry_of(&snap);
        let secret = snap.is_sensitive() || crate::present::node::is_secret(&entry, &snap);
        let capable =
            !secret && !self.review.text_failed.contains(&nav) && collect::wants_lines(&snap);
        if capable {
            // R5-6: the cached model already carries the surface; walk the mirror only once.
            let surface = self
                .review
                .text
                .as_ref()
                .filter(|m| m.node == nav)
                .map_or_else(|| self.surface_of(nav).unwrap_or(nav), |m| m.surface);
            return self.exec_object_text_lines(
                cur, nav, &snap, surface, offset, text_line, mv, rep, attempts, fx,
            );
        }
        if self.review.text.as_ref().is_some_and(|m| m.node == nav) {
            self.review.text = None;
        }
        self.exec_object_text_flat(cur, &snap, offset, mv, rep, fx)
    }

    /// M4a flat object review over the node's presentation text (also the fallback of a Text
    /// model that the connector refused or failed).
    #[allow(clippy::too_many_arguments)]
    fn exec_object_text_flat(
        &mut self,
        cur: &ReviewCursor,
        snap: &NodeSnapshot,
        offset: u32,
        mv: FlatMove,
        rep: u8,
        fx: &mut ReaderEffects,
    ) -> Step {
        let text = zone::flat_text(snap);
        let units = SimpleUnits;
        let (new_offset, said, boundary) = match mv {
            FlatMove::CurLine => (offset, text.clone(), false),
            FlatMove::PrevLine
            | FlatMove::Top
            | FlatMove::StartOfLine
            | FlatMove::PrevPage
            | FlatMove::Above => {
                let edge = matches!(
                    mv,
                    FlatMove::PrevLine | FlatMove::PrevPage | FlatMove::Above
                );
                (
                    0,
                    if edge {
                        t(M::ReviewTop).to_owned()
                    } else {
                        text.clone()
                    },
                    edge,
                )
            }
            FlatMove::NextLine
            | FlatMove::Bottom
            | FlatMove::EndOfLine
            | FlatMove::NextPage
            | FlatMove::Below => {
                let edge = matches!(
                    mv,
                    FlatMove::NextLine | FlatMove::NextPage | FlatMove::Below
                );
                (
                    0,
                    if edge {
                        t(M::ReviewBottom).to_owned()
                    } else {
                        text.clone()
                    },
                    edge,
                )
            }
            FlatMove::CurWord | FlatMove::CurChar => {
                let unit = if mv == FlatMove::CurWord {
                    Unit::Word
                } else {
                    Unit::Char
                };
                let s = units
                    .at(&text, offset, unit)
                    .map(|r| slice(&text, &r))
                    .unwrap_or_default();
                (offset, s, false)
            }
            FlatMove::NextWord | FlatMove::PrevWord | FlatMove::NextChar | FlatMove::PrevChar => {
                let unit = if matches!(mv, FlatMove::NextWord | FlatMove::PrevWord) {
                    Unit::Word
                } else {
                    Unit::Char
                };
                let dir = if matches!(mv, FlatMove::NextWord | FlatMove::NextChar) {
                    Dir::Fwd
                } else {
                    Dir::Back
                };
                match units.next(&text, offset, unit, dir) {
                    Some(r) => {
                        let s = slice(&text, &r);
                        (r.start, s, false)
                    }
                    None => (
                        offset,
                        if dir == Dir::Fwd {
                            t(M::ReviewBottom).to_owned()
                        } else {
                            t(M::ReviewTop).to_owned()
                        },
                        true,
                    ),
                }
            }
        };
        let spoken = self.review_voice(mv, boundary, rep, &said);
        self.say(
            if spoken.is_empty() {
                t(M::WordBlank)
            } else {
                &spoken
            },
            fx,
        );
        self.set_cursor(ReviewCursor {
            nav: cur.nav,
            pos: ReviewPos::Object {
                offset: new_offset,
                text_line: None,
            },
        });
        let secret = snap.is_sensitive()
            || crate::present::node::is_secret(&crate::present::entry_of(snap), snap);
        if secret {
            self.braille_review_items(&[], true, fx);
        } else {
            self.braille_review_items(&[Item::Text(said.clone())], false, fx);
        }
        Step::Done
    }

    /// One object-review move over the 64-line text window (ADR-0035 2.4).
    #[allow(clippy::too_many_arguments)]
    fn exec_object_text_lines(
        &mut self,
        cur: &ReviewCursor,
        nav: NodeKey,
        snap: &NodeSnapshot,
        surface: NodeKey,
        offset: u32,
        text_line: Option<u32>,
        mv: FlatMove,
        rep: u8,
        attempts: u8,
        fx: &mut ReaderEffects,
    ) -> Step {
        if self.review.text.as_ref().is_none_or(|m| m.node != nav) {
            let unit = self.dir.text_unit(nav.app);
            self.review.text = Some(super::text::new_model(nav, surface, unit));
        }
        let step = self.review.text.as_ref().map_or(
            TextStep::Need {
                offset,
                hint: text_line,
            },
            |m| m.step(offset, text_line, mv, &SimpleUnits),
        );
        match step {
            TextStep::Ready(out) => {
                self.finish_text_move(cur, offset, text_line, mv, rep, &out, fx)
            }
            TextStep::Need {
                offset: need_offset,
                hint,
            } => {
                let page = matches!(mv, FlatMove::PrevPage | FlatMove::NextPage);
                let timed_out = self.budget_spent(self.now);
                let over = attempts >= self.review.limits.nav_suspensions || timed_out;
                if page {
                    // A page crossing the cached window loads one line per fetch; when the page
                    // budget or the 25-line span is reached it clamps to the fetched edge and
                    // keeps the text model, never falling back to flat object text (M3).
                    let span_done = u32::from(attempts) >= crate::browse::cursor::LINES_PER_PAGE;
                    if timed_out || span_done {
                        if let Some(out) = self
                            .review
                            .text
                            .as_ref()
                            .and_then(|m| m.page_clamp(mv == FlatMove::NextPage))
                        {
                            return self
                                .finish_text_move(cur, offset, text_line, mv, rep, &out, fx);
                        }
                        self.say(t(M::WordBlank), fx);
                        return Step::Done;
                    }
                } else if over {
                    return self.text_fallback(nav, cur, snap, mv, rep, fx);
                }
                if !page && let Some(m) = self.review.text.as_mut() {
                    m.prefetch_cancel();
                }
                let (req, effect) = self.text_fetch_effect(nav, need_offset, INTERACTIVE_CLASS);
                Step::Suspend {
                    what: What::Text {
                        req,
                        node: nav,
                        offset: need_offset,
                        hint,
                    },
                    effect: Box::new(effect),
                    wait: INTERACTIVE_WAIT,
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_text_move(
        &mut self,
        cur: &ReviewCursor,
        old_offset: u32,
        old_line: Option<u32>,
        mv: FlatMove,
        rep: u8,
        out: &TextOut,
        fx: &mut ReaderEffects,
    ) -> Step {
        let spoken = self.review_voice(mv, out.boundary, rep, &out.said);
        self.say(
            if spoken.is_empty() {
                t(M::WordBlank)
            } else {
                &spoken
            },
            fx,
        );
        let (offset, line) = if out.boundary {
            (old_offset, old_line)
        } else {
            (out.offset, out.line)
        };
        self.set_cursor(ReviewCursor {
            nav: cur.nav,
            pos: ReviewPos::Object {
                offset,
                text_line: line,
            },
        });
        self.braille_review_current(fx);
        Step::Done
    }

    /// A text fetch failed (or the step budget was spent): fall back to the flat presentation
    /// text and remember the node as not text-capable for this navigator.
    #[allow(clippy::too_many_arguments)]
    fn text_fallback(
        &mut self,
        nav: NodeKey,
        cur: &ReviewCursor,
        snap: &NodeSnapshot,
        mv: FlatMove,
        rep: u8,
        fx: &mut ReaderEffects,
    ) -> Step {
        self.review.mark_text_failed(nav);
        if self.review.text.as_ref().is_some_and(|m| m.node == nav) {
            self.review.text = None;
        }
        self.review_text_reset_pos(nav);
        let cur = self.cursor().unwrap_or(*cur);
        self.exec_object_text_flat(&cur, snap, 0, mv, rep, fx)
    }

    fn review_text_reset_pos(&mut self, node: NodeKey) {
        let Some(cur) = self.cursor() else { return };
        if cur.nav.node() == Some(node) && matches!(cur.pos, ReviewPos::Object { .. }) {
            self.set_cursor(ReviewCursor {
                nav: cur.nav,
                pos: ReviewPos::Object {
                    offset: 0,
                    text_line: None,
                },
            });
        }
    }

    fn text_fetch_effect(
        &mut self,
        node: NodeKey,
        offset: u32,
        class: BudgetClass,
    ) -> (TextReqId, ReaderEffect) {
        self.text.next_req = self.text.next_req.wrapping_add(1);
        let req = TextReqId(self.text.next_req);
        (
            req,
            ReaderEffect::TextFetch {
                req,
                op: super::text::line_op(node, offset),
                class,
                epoch: self.epoch.current(),
            },
        )
    }

    fn review_text_send_prefetch(&mut self, spec: TextFetchSpec, fx: &mut ReaderEffects) {
        let _ = spec.dir;
        let Some(node) = self.review.text.as_ref().map(|m| m.node) else {
            return;
        };
        let (req, effect) = self.text_fetch_effect(node, spec.offset, PREFETCH_CLASS);
        if let Some(m) = self.review.text.as_mut() {
            m.prefetch_sent(req);
        }
        fx.push(effect);
    }

    fn review_text_prefetch_after(&mut self, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Review { .. }) || !matches!(self.review.op, OpState::Idle) {
            return;
        }
        let Some(cur) = self.cursor() else { return };
        let (ReviewNode::Node(nav), ReviewPos::Object { offset, .. }) = (cur.nav, cur.pos) else {
            return;
        };
        let Some(spec) = self
            .review
            .text
            .as_mut()
            .filter(|m| m.node == nav)
            .and_then(|m| m.start_prefetch(offset))
        else {
            return;
        };
        self.review_text_send_prefetch(spec, fx);
    }

    /// Text caret/edit events for the current object-review text node (ADR-0035 2.4 TX-3).
    pub(crate) fn review_text_msg(
        &mut self,
        m: TextMsg,
        fx: &mut ReaderEffects,
    ) -> Option<TextMsg> {
        match m {
            TextMsg::Caret { node, offset } => {
                self.review_text_caret(node, offset);
                Some(TextMsg::Caret { node, offset })
            }
            TextMsg::Edit { node, delta } => {
                self.review_text_edit(node, &delta);
                Some(TextMsg::Edit { node, delta })
            }
            TextMsg::Selection { node } => Some(TextMsg::Selection { node }),
            TextMsg::Fetched { req, epoch, result } => {
                if self.review_text_owns(req) {
                    self.review_text_fetched(req, result, fx);
                    None
                } else {
                    Some(TextMsg::Fetched { req, epoch, result })
                }
            }
            TextMsg::Progress(p) => {
                self.review_text_progress(&p, fx);
                Some(TextMsg::Progress(p))
            }
        }
    }

    fn review_text_owns(&self, req: TextReqId) -> bool {
        if matches!(&self.review.op, OpState::Pending(p)
            if matches!(p.what, What::Text { req: r, .. } | What::Selection { req: r, .. }
                | What::MoveCaret { req: r, .. } if r == req))
        {
            return true;
        }
        if self
            .review
            .text_say_all
            .as_ref()
            .is_some_and(|s| s.pending_fetch == Some(req))
        {
            return true;
        }
        self.review
            .text
            .as_ref()
            .is_some_and(|m| m.prefetch_waiting(req))
    }

    fn review_text_fetched(
        &mut self,
        req: TextReqId,
        result: Result<Reply, BackendError>,
        fx: &mut ReaderEffects,
    ) {
        let now = self.now;
        if let Some(p) = self.take_pending(|w| {
            matches!(
                w,
                What::Text { req: r, .. }
                    | What::Selection { req: r, .. }
                    | What::MoveCaret { req: r, .. }
                    if r == req
            )
        }) {
            match p.what {
                What::Selection { node, end, .. } => {
                    self.finish_selection_reply(p, node, end, result, now, fx);
                    return;
                }
                What::MoveCaret { node, .. } => {
                    self.finish_move_caret_reply(p, node, &result, now, fx);
                    return;
                }
                What::Text {
                    node, offset, hint, ..
                } => {
                    if self.node_secret_or_gone_now(node) {
                        self.drop_secret_text(node, false);
                        self.finish_queue(p.queued, now, fx);
                        return;
                    }
                    let model_ok = self.review.text.as_ref().is_some_and(|m| m.node == node);
                    if !model_ok {
                        self.resume(p, Some(NavFetchError::Failed), now, fx);
                        return;
                    }
                    match result {
                        Ok(Reply::Unit(unit)) => {
                            if let Some(m) = self.review.text.as_mut() {
                                m.apply_reply(&unit, offset, hint);
                            }
                            self.resume(p, None, now, fx);
                            self.review_text_prefetch_after(fx);
                        }
                        Ok(_) => {
                            self.review.mark_text_failed(node);
                            if self.review.text.as_ref().is_some_and(|m| m.node == node) {
                                self.review.text = None;
                            }
                            self.review_text_reset_pos(node);
                            self.resume(p, Some(NavFetchError::Failed), now, fx);
                        }
                        Err(BackendError::Gone) => {
                            self.review_text_gone(node);
                            self.resume(p, Some(NavFetchError::Gone), now, fx);
                        }
                        Err(e) => {
                            self.review.mark_text_failed(node);
                            if self.review.text.as_ref().is_some_and(|m| m.node == node) {
                                self.review.text = None;
                            }
                            self.review_text_reset_pos(node);
                            self.resume(p, Some(NavFetchError::from(&e)), now, fx);
                        }
                    }
                    return;
                }
                What::Nav(_)
                | What::Build(_)
                | What::StatusBar(_)
                | What::Act(_, _, _)
                | What::Term => {
                    return;
                }
            }
        }
        if let Some(state) = self
            .review
            .text_say_all
            .as_ref()
            .filter(|s| s.pending_fetch == Some(req))
        {
            let node = state.node;
            let offset = state.next_offset;
            let hint = state.next_line;
            if self.epoch.current() != state.epoch {
                self.review.text_say_all = None;
                return;
            }
            if self.node_secret_or_gone_now(node) {
                self.drop_secret_text(node, true);
                return;
            }
            let Ok(Reply::Unit(unit)) = result else {
                self.review.text_say_all = None;
                return;
            };
            let Some(m) = self.review.text.as_mut().filter(|m| m.node == node) else {
                self.review.text_say_all = None;
                return;
            };
            m.apply_reply(&unit, offset, hint);
            if let Some(s) = self.review.text_say_all.as_mut() {
                s.pending_fetch = None;
            }
            self.review_say_all_pump(fx);
            return;
        }
        if self
            .review
            .text
            .as_ref()
            .is_some_and(|m| m.prefetch_waiting(req))
        {
            match result {
                Ok(Reply::Unit(unit)) => {
                    let next = self
                        .review
                        .text
                        .as_mut()
                        .and_then(|m| m.prefetch_reply(req, &unit));
                    if let Some(spec) = next {
                        self.review_text_send_prefetch(spec, fx);
                    }
                    self.review_text_sync_cursor();
                }
                _ => {
                    if let Some(m) = self.review.text.as_mut() {
                        m.prefetch_cancel();
                    }
                }
            }
        }
    }

    fn review_text_sync_cursor(&mut self) {
        let Some(m) = self.review.text.as_ref() else {
            return;
        };
        let Some(cur) = self.cursor() else { return };
        let (ReviewNode::Node(nav), ReviewPos::Object { offset, text_line }) = (cur.nav, cur.pos)
        else {
            return;
        };
        if m.node != nav {
            return;
        }
        let Some((Some(line), _)) = m.line_at_offset(offset) else {
            return;
        };
        if text_line != Some(line) {
            self.set_cursor(ReviewCursor {
                nav: cur.nav,
                pos: ReviewPos::Object {
                    offset,
                    text_line: Some(line),
                },
            });
        }
    }

    fn review_text_gone(&mut self, node: NodeKey) {
        let surface = self
            .review
            .text
            .as_ref()
            .filter(|m| m.node == node)
            .map(|m| m.surface);
        if self.review.text.as_ref().is_some_and(|m| m.node == node) {
            self.review.text = None;
        }
        let Some(cur) = self.cursor() else { return };
        if cur.nav.node() != Some(node) {
            return;
        }
        let live = |k: NodeKey| k != node && !matches!(self.dir.view(k), Lookup::Gone);
        let fallback = if let Some(s) = surface
            && live(s)
        {
            Some(s)
        } else {
            // R5-8: no live surface of its own: use the same live origin/current fallback as
            // document review instead of leaving the cursor on a dead node.
            let origin = match self.mode {
                Mode::Review { origin, .. } => origin.node.node(),
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => None,
            };
            origin
                .filter(|k| live(*k))
                .or_else(|| self.current_node().filter(|k| live(*k)))
        };
        if let Some(k) = fallback {
            self.review.counters.review_nav_gone += 1;
            self.set_cursor(ReviewCursor {
                nav: ReviewNode::Node(k),
                pos: ReviewPos::Object {
                    offset: 0,
                    text_line: None,
                },
            });
        }
    }

    fn review_text_caret(&mut self, node: NodeKey, offset: u32) {
        if !self.cmd.effective.review.caret_follows {
            return;
        }
        let Some(cur) = self.cursor() else { return };
        let (
            ReviewNode::Node(nav),
            ReviewPos::Object {
                offset: old,
                text_line,
            },
        ) = (cur.nav, cur.pos)
        else {
            return;
        };
        if nav != node {
            return;
        }
        let (line, clear) = match self.review.text.as_ref().filter(|m| m.node == node) {
            Some(m) if !m.is_empty() => match m.line_at_offset(offset) {
                Some((line, _)) => (line.or(text_line), false),
                None => (None, true),
            },
            Some(_) | None => {
                if offset == old {
                    (text_line, false)
                } else {
                    (None, true)
                }
            }
        };
        if clear && let Some(m) = self.review.text.as_mut() {
            m.drop_window();
        }
        self.set_cursor(ReviewCursor {
            nav: cur.nav,
            pos: ReviewPos::Object {
                offset,
                text_line: line,
            },
        });
    }

    fn review_text_edit(&mut self, node: NodeKey, delta: &TextDelta) {
        let Some(cur) = self.cursor() else { return };
        let (ReviewNode::Node(nav), ReviewPos::Object { offset, text_line }) = (cur.nav, cur.pos)
        else {
            return;
        };
        if nav != node && self.review.text.as_ref().is_none_or(|m| m.node != node) {
            return;
        }
        let caret_follows = self.cmd.effective.review.caret_follows;
        let mut pos_offset = offset;
        let mut pos_line = text_line;
        let newlines = delta_newlines(delta);
        match delta {
            TextDelta::Insert {
                offset: at,
                len,
                text: _,
            } => {
                if pos_offset > *at || (caret_follows && pos_offset >= *at) {
                    pos_offset = pos_offset.saturating_add(*len);
                    if let Some(i) = pos_line.as_mut() {
                        *i = i.saturating_add(newlines);
                    }
                }
            }
            TextDelta::Delete {
                offset: at,
                len,
                text: _,
            } => {
                let end = at.saturating_add(*len);
                if pos_offset >= end {
                    pos_offset = pos_offset.saturating_sub(*len);
                    if let Some(i) = pos_line.as_mut() {
                        *i = i.saturating_sub(newlines);
                    }
                } else if pos_offset > *at {
                    pos_offset = *at;
                    if let Some(i) = pos_line.as_mut() {
                        *i = i.saturating_sub(newlines);
                    }
                }
            }
            TextDelta::Replaced { text: _ } => {}
        }
        if matches!(&self.review.op, OpState::Pending(p)
            if matches!(p.what, What::Text { node: n, .. } if n == node))
        {
            self.abandon_pending();
        }
        if let Some(m) = self.review.text.as_mut().filter(|m| m.node == node) {
            m.invalidate();
        }
        self.review.text_say_all = None;
        if nav == node {
            self.set_cursor(ReviewCursor {
                nav: cur.nav,
                pos: ReviewPos::Object {
                    offset: pos_offset,
                    text_line: pos_line,
                },
            });
        }
    }

    /// Whether a native node is known to be secret now. A zone target whose snapshot was never
    /// mirrored (`Miss`) or was removed (`Gone`) carries no secret evidence; this is the
    /// unknown-new rule for synthetic/unmirrored zones (BUG-C). Callers that hold cached
    /// mirror-sourced plaintext use [`Self::node_secret_or_gone_now`].
    pub(crate) fn node_secret_now(&self, node: NodeKey) -> bool {
        match self.dir.view(node) {
            Lookup::Hit(v) => {
                let entry = entry_of(&v.snap);
                v.snap.is_sensitive() || crate::present::node::is_secret(&entry, &v.snap)
            }
            Lookup::Miss | Lookup::Gone => false,
        }
    }

    /// Whether `node` is secret now or missing: a node with cached plaintext that is no longer
    /// a live non-secret snapshot (`Miss`, `Gone`, or a secret `Hit`) must be dropped and any
    /// say-all using it stopped (R9-M1). Mirror eviction and tombstone expiry both read `Miss`
    /// (or `Gone`), so they fail closed here.
    pub(crate) fn node_secret_or_gone_now(&self, node: NodeKey) -> bool {
        match self.dir.view(node) {
            Lookup::Hit(v) => {
                let entry = entry_of(&v.snap);
                v.snap.is_sensitive() || crate::present::node::is_secret(&entry, &v.snap)
            }
            Lookup::Miss | Lookup::Gone => true,
        }
    }

    /// Whether a cached line of a mirror-built screen model carries plaintext of a node that
    /// became secret or left the mirror. Synthetic/unmirrored models keep the BUG-C rule (a
    /// never-mirrored zone carries no secret evidence).
    pub(crate) fn line_secret_or_gone_now(&self, model: &LineModel, line: usize) -> bool {
        if !model.mirror_backed {
            return model
                .line_zones(line)
                .iter()
                .any(|z| matches!(z.node, ZoneTarget::Node(k) if self.node_secret_now(k)));
        }
        model.line_zones(line).iter().any(|z| match z.node {
            ZoneTarget::Node(k) => self.node_secret_or_gone_now(k),
            ZoneTarget::Doc { .. } => false,
        })
    }

    /// Whether a document node (or an ancestor) is a secret field now (fail closed when the
    /// document is gone).
    pub(crate) fn doc_secret_now(&self, doc: DocId, node: DocNodeId) -> bool {
        match self.web.as_ref().and_then(|b| b.docs.get(doc)) {
            Some(h) => h.read.with(|d| crate::speakable::secret(d, node)),
            None => true,
        }
    }

    /// The pointer row of the current review cursor (ADR-0035 2.9): flat Screen/Document zone
    /// first, else the navigator. In Browse/Focus modes the virtual cursor or the focused object
    /// is the row. Secret and desktop rows are refused, never targeted.
    pub(crate) fn review_pointer_row(&self) -> PointerRow {
        if let Mode::Review { cursor, .. } = self.mode {
            if cursor.nav.is_desktop() {
                return PointerRow::Refused(Refusal::Desktop);
            }
            let flat = match cursor.pos {
                ReviewPos::Screen(Some(p)) | ReviewPos::Document(Some(p)) => Some(p),
                ReviewPos::Screen(None) | ReviewPos::Document(None) | ReviewPos::Object { .. } => {
                    None
                }
            };
            if let Some(p) = flat {
                return self.flat_pointer_row(&p);
            }
            return self.nav_pointer_row(cursor.nav, &cursor.pos);
        }
        if matches!(self.mode, Mode::Browse { .. }) {
            let Some(node) = self.web_cursor_key() else {
                return PointerRow::Refused(Refusal::NoLocation);
            };
            if let Some((doc, dnode)) = self
                .web
                .as_ref()
                .and_then(|b| b.join.get(node))
                .filter(|(d, _)| self.web.as_ref().is_some_and(|b| b.docs.get(*d).is_some()))
                && self.doc_secret_now(doc, dnode)
            {
                return PointerRow::Refused(Refusal::Secret);
            }
            return self.refuse_secret_row(PointerRow::Native { node, offset: None });
        }
        match self.focus {
            FocusState::Focused { node, .. } => {
                if self.node_secret_or_gone_now(node) {
                    PointerRow::Refused(Refusal::Secret)
                } else {
                    PointerRow::Native { node, offset: None }
                }
            }
            FocusState::NoFocus | FocusState::Settling { .. } | FocusState::Orphaned { .. } => {
                PointerRow::Refused(Refusal::NoLocation)
            }
        }
    }

    /// The pointer row of a flat position, read from the model that owns `p.model`.
    fn flat_pointer_row(&self, p: &FlatPos) -> PointerRow {
        let join = |doc: DocId, node: DocNodeId| {
            self.web
                .as_ref()
                .and_then(|b| b.join.as_ref().key_of(doc, node))
        };
        let secret = |doc: DocId, node: DocNodeId| self.doc_secret_now(doc, node);
        let models = [
            self.review.cur.as_ref(),
            self.review.prev.as_ref(),
            self.review.held.as_ref(),
        ];
        for m in models.into_iter().flatten() {
            if m.id != p.model {
                continue;
            }
            if let Some((_, z)) = super::flat::zone_at(m, p.line, p.zone) {
                let row = row_for_zone(z.node, &z.kind, p.offset, &join, &secret);
                return self.refuse_secret_row(row);
            }
        }
        if let Some(m) = self.review.doc.as_ref().filter(|m| m.model == p.model)
            && let Some(line) = m.line_data(p.line)
            && let Some(z) = line.zones.get(usize::from(p.zone))
        {
            let target = ZoneTarget::Doc {
                doc: m.doc,
                node: z.target,
            };
            let row = row_for_zone(target, &z.kind, p.offset, &join, &secret);
            return self.refuse_secret_row(row);
        }
        // The model is gone: the anchor still names the target; a text offset is unknown.
        match p.anchor.node {
            ZoneTarget::Doc { doc, node } => {
                let row = row_for_zone(
                    ZoneTarget::Doc { doc, node },
                    &super::model::ZoneKind::Object,
                    p.offset,
                    &join,
                    &secret,
                );
                self.refuse_secret_row(row)
            }
            ZoneTarget::Node(node) => {
                self.refuse_secret_row(PointerRow::Native { node, offset: None })
            }
        }
    }

    /// The pointer row of a navigator and position (Object Doc, Object Node/Text, Desktop).
    fn nav_pointer_row(&self, nav: ReviewNode, pos: &ReviewPos) -> PointerRow {
        match nav {
            ReviewNode::Desktop => PointerRow::Refused(Refusal::Desktop),
            ReviewNode::Doc { doc, node } => {
                if self.web.as_ref().and_then(|b| b.docs.get(doc)).is_none() {
                    return PointerRow::Refused(Refusal::NoLocation);
                }
                let native = self
                    .web
                    .as_ref()
                    .and_then(|b| b.join.as_ref().key_of(doc, node));
                let row = PointerRow::Doc { doc, node, native };
                self.refuse_secret_row(row)
            }
            ReviewNode::Node(node) => {
                let offset = match *pos {
                    ReviewPos::Object { offset, text_line }
                        if text_line.is_some()
                            || self.review.text.as_ref().is_some_and(|m| m.node == node) =>
                    {
                        Some(offset)
                    }
                    ReviewPos::Object { .. } | ReviewPos::Screen(_) | ReviewPos::Document(_) => {
                        None
                    }
                };
                let row = PointerRow::Native { node, offset };
                self.refuse_secret_row(row)
            }
        }
    }

    fn refuse_secret_row(&self, row: PointerRow) -> PointerRow {
        match &row {
            PointerRow::Native { node, .. } if self.node_secret_or_gone_now(*node) => {
                PointerRow::Refused(Refusal::Secret)
            }
            PointerRow::Doc { doc, node, .. } if self.doc_secret_now(*doc, *node) => {
                PointerRow::Refused(Refusal::Secret)
            }
            PointerRow::Native { .. } | PointerRow::Doc { .. } | PointerRow::Refused(_) => row,
        }
    }

    /// Drop cached text of a node that became secret and any operation waiting on it; cancel
    /// already-queued say-all speech by advancing the epoch (R5-2).
    fn drop_secret_text(&mut self, node: NodeKey, cancel_speech: bool) {
        if self.review.text.as_ref().is_some_and(|m| m.node == node) {
            self.review.text = None;
        }
        if self
            .review
            .text_say_all
            .as_ref()
            .is_some_and(|s| s.node == node)
        {
            self.review.text_say_all = None;
        }
        let drop_pending = matches!(&self.review.op, OpState::Pending(p) if matches!(
            p.what,
            What::Text { node: n, .. }
                | What::Selection { node: n, .. }
                | What::MoveCaret { node: n, .. }
                if n == node
        ));
        if drop_pending {
            self.abandon_pending();
        }
        if cancel_speech {
            self.epoch.advance();
        }
    }

    fn finish_move_caret_reply(
        &mut self,
        p: Pending,
        node: NodeKey,
        result: &Result<Reply, BackendError>,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        if self.superseded(&p) {
            return;
        }
        match result {
            Ok(_) => {}
            Err(BackendError::Gone) => {
                self.review_text_gone(node);
                self.say(t(M::ReviewNoEditable), fx);
            }
            Err(_) => {
                self.review.counters.review_move_focus_unsupported += 1;
                self.say(t(M::ReviewNoEditable), fx);
            }
        }
        self.finish_queue(p.queued, now, fx);
    }

    fn finish_selection_reply(
        &mut self,
        p: Pending,
        node: NodeKey,
        end: bool,
        result: Result<Reply, BackendError>,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        if self.superseded(&p) {
            return;
        }
        let ranges = match result {
            Ok(Reply::Selections(sel)) => sel.ranges,
            Ok(_) => Vec::new(),
            Err(BackendError::Gone) => {
                self.review_text_gone(node);
                self.say(t(M::ReviewNoSelection), fx);
                self.finish_queue(p.queued, now, fx);
                return;
            }
            Err(_) => {
                self.say(t(M::ReviewNoSelection), fx);
                self.finish_queue(p.queued, now, fx);
                return;
            }
        };
        let mut lo: Option<u32> = None;
        let mut hi: Option<u32> = None;
        for (r, _) in &ranges {
            if r.start < r.end {
                lo = Some(lo.map_or(r.start, |v| v.min(r.start)));
                hi = Some(hi.map_or(r.end, |v| v.max(r.end)));
            }
        }
        let (Some(lo), Some(hi)) = (lo, hi) else {
            self.say(t(M::ReviewNoSelection), fx);
            self.finish_queue(p.queued, now, fx);
            return;
        };
        let target = if end { hi.saturating_sub(1) } else { lo };
        let same = self
            .cursor()
            .is_some_and(|c| c.nav.node() == Some(node) && c.kind() == ReviewKind::Object);
        if self.node_secret_or_gone_now(node) {
            self.drop_secret_text(node, false);
            self.finish_queue(p.queued, now, fx);
            return;
        }
        if !same {
            self.finish_queue(p.queued, now, fx);
            return;
        }
        let text_line = self
            .review
            .text
            .as_ref()
            .filter(|m| m.node == node)
            .and_then(|m| m.line_containing(target).and_then(|(abs, _)| abs));
        self.set_cursor(ReviewCursor {
            nav: ReviewNode::Node(node),
            pos: ReviewPos::Object {
                offset: target,
                text_line,
            },
        });
        let mut tmp = ReaderEffects::new();
        let step = self.exec_flat(FlatMove::CurLine, p.rep, p.attempts, now, &mut tmp);
        if !matches!(step, Step::Suspend { .. }) {
            self.attach_pending(&mut tmp);
        }
        fx.extend(tmp);
        let cmd = RCmd::Flat(FlatMove::CurLine);
        if let Some(rest) = self.settle(step, (cmd, p.rep, p.attempts), p.queued, now, fx) {
            self.finish_queue(rest, now, fx);
        }
    }

    pub(crate) fn review_text_after(&mut self, _now: Instant, _fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Review { .. }) {
            if self.review.text.is_some() {
                self.review.text = None;
            }
            self.review.text_failed.clear();
            self.review.text_say_all = None;
            self.review.line_say_all = None;
            self.review.pending_kind = None;
            self.review.pending_phrase = None;
            self.review.switch_target = None;
            return;
        }
        let object_node = match &self.mode {
            Mode::Review { cursor, .. } if cursor.kind() == ReviewKind::Object => cursor.nav.node(),
            Mode::Focus
            | Mode::Browse { .. }
            | Mode::Review { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => None,
        };
        if self
            .review
            .text
            .as_ref()
            .is_some_and(|m| Some(m.node) != object_node)
        {
            self.review.text = None;
        }
        let live = match (&self.mode, &self.review.text_say_all) {
            (Mode::Review { cursor, .. }, Some(s)) => {
                cursor.kind() == ReviewKind::Object
                    && cursor.nav.node() == Some(s.node)
                    && self.epoch.current() == s.epoch
                    && self.review.text.as_ref().is_some_and(|m| m.node == s.node)
            }
            _ => true,
        };
        if !live {
            self.review.text_say_all = None;
        }
        // A node that became secret while cached or read must not keep its plaintext or keep
        // speaking it (R5-2).
        let secret_node = self
            .review
            .text
            .as_ref()
            .map(|m| m.node)
            .or_else(|| self.review.text_say_all.as_ref().map(|s| s.node));
        if let Some(node) = secret_node
            && self.node_secret_or_gone_now(node)
        {
            let active = self.review.text_say_all.is_some();
            self.drop_secret_text(node, active);
        }
        self.check_line_say_all_secret();
    }

    /// Whether a pressed key at `epoch` interrupts the active review say-all (S1/R5-7): only a
    /// key whose epoch moved past the say-all's own epoch does; a lone modifier or pause toggle
    /// carries the same epoch.
    pub(crate) fn review_say_all_aborts_for(&self, epoch: Epoch) -> bool {
        self.review
            .text_say_all
            .as_ref()
            .is_some_and(|s| epoch > s.epoch)
            || self
                .review
                .line_say_all
                .as_ref()
                .is_some_and(|s| epoch > s.epoch)
    }

    pub(crate) fn review_text_say_all_abort(&mut self) {
        self.review.text_say_all = None;
        self.review.line_say_all = None;
        self.review.pending_kind = None;
        self.review.pending_phrase = None;
        self.review.switch_target = None;
        if matches!(&self.review.op, OpState::Pending(p)
            if matches!(p.cmd, RCmd::SayAll | RCmd::ReadWindow))
        {
            self.review.op = OpState::Idle;
        }
    }

    /// `review.say_all` (ADR-0035 2.7): Text model, Document/screen lines, or an object's
    /// full text. Chunked per line, aborted by any interrupting key or speech stop.
    fn exec_say_all(&mut self, attempts: u8, now: Instant, fx: &mut ReaderEffects) -> Step {
        let Some(cur) = self.cursor_or_enter(fx) else {
            return Step::Done;
        };
        if cur.nav.is_desktop() {
            self.say(t(M::ReviewUnavailable), fx);
            return Step::Done;
        }
        // Document source: Document kind, a doc navigator, or Screen over a document mirror.
        if cur.kind() == ReviewKind::Document
            || cur.nav.is_doc()
            || (cur.kind() == ReviewKind::Screen && self.doc_ref_for(cur.nav).is_some())
        {
            if let Some(model) = self.doc_source_model(cur.nav) {
                let total = model.total_lines();
                if total == 0 {
                    self.say(t(M::WordBlank), fx);
                    return Step::Done;
                }
                let from = match cur.pos {
                    ReviewPos::Document(Some(p)) | ReviewPos::Screen(Some(p)) => {
                        p.line.min(total.saturating_sub(1))
                    }
                    ReviewPos::Object { .. } if cur.nav.is_doc() => self
                        .doc_anchor_pos(&model, cur.nav)
                        .map_or(0, |p| p.line.min(total.saturating_sub(1))),
                    ReviewPos::Object { .. } | ReviewPos::Screen(_) | ReviewPos::Document(_) => 0,
                };
                return self.start_line_say_all(LineSayAllSource::Document(model), from, fx);
            }
            if cur.kind() == ReviewKind::Document || cur.nav.is_doc() {
                return self.doc_lost(&cur, fx);
            }
        }
        if cur.kind() == ReviewKind::Screen {
            let Some(nav) = cur.nav.node() else {
                self.say(t(M::ReviewUnavailable), fx);
                return Step::Done;
            };
            let model = match self.screen_say_model(nav, attempts, fx) {
                Ok(m) => m,
                Err(step) => return step,
            };
            if model.lines.is_empty() {
                self.say(t(M::WordBlank), fx);
                return Step::Done;
            }
            let from = match cur.pos {
                ReviewPos::Screen(Some(p)) if p.model == model.id => p
                    .line
                    .min(u32::try_from(model.lines.len().saturating_sub(1)).unwrap_or(0)),
                ReviewPos::Screen(_) | ReviewPos::Document(_) | ReviewPos::Object { .. } => {
                    self.anchor_for_nav(&model, cur.nav).map_or(0, |p| p.line)
                }
            };
            let from = screen_say_start(&model, from);
            return self.start_line_say_all(LineSayAllSource::Screen(model), from, fx);
        }
        // Object review over a Text model (ADR-0035 2.4, S-13).
        let ReviewNode::Node(nav) = cur.nav else {
            self.say(t(M::ReviewUnavailable), fx);
            return Step::Done;
        };
        let snap = match self.dir.view(nav) {
            Lookup::Hit(v) => v.snap,
            Lookup::Miss => {
                if attempts >= self.review.limits.nav_suspensions {
                    self.say(t(M::ReviewNotResponding), fx);
                    return Step::Done;
                }
                return self.nav_suspend(NavOp::Node { node: nav });
            }
            Lookup::Gone => {
                self.say(t(M::ReviewObjectGone), fx);
                return Step::Done;
            }
        };
        let entry = entry_of(&snap);
        let secret = snap.is_sensitive() || crate::present::node::is_secret(&entry, &snap);
        if secret {
            // Never read cached plaintext of a node that is secret now (R5-2).
            self.drop_secret_text(nav, false);
            self.say(t(M::WordBlank), fx);
            return Step::Done;
        }
        let capable = !self.review.text_failed.contains(&nav) && collect::wants_lines(&snap);
        if !capable {
            if self.review.text.as_ref().is_some_and(|m| m.node == nav) {
                self.review.text = None;
            }
            let text = zone::flat_text(&snap);
            let said = if text.trim().is_empty() {
                t(M::WordBlank)
            } else {
                &text
            };
            self.say(said, fx);
            return Step::Done;
        }
        let surface = self
            .review
            .text
            .as_ref()
            .filter(|m| m.node == nav)
            .map_or_else(|| self.surface_of(nav).unwrap_or(nav), |m| m.surface);
        if self.review.text.as_ref().is_none_or(|m| m.node != nav) {
            let unit = self.dir.text_unit(nav.app);
            self.review.text = Some(super::text::new_model(nav, surface, unit));
        }
        if let Some(m) = self.review.text.as_mut() {
            m.prefetch_cancel();
        }
        let (offset, text_line) = match cur.pos {
            ReviewPos::Object { offset, text_line } => (offset, text_line),
            ReviewPos::Screen(_) | ReviewPos::Document(_) => (0, None),
        };
        let has_line = self
            .review
            .text
            .as_ref()
            .and_then(|m| m.line_containing(offset))
            .is_some();
        if !has_line {
            let at_end = self
                .review
                .text
                .as_ref()
                .is_some_and(|m| m.at_end() && m.is_empty());
            if at_end {
                self.say(t(M::WordBlank), fx);
                return Step::Done;
            }
            if attempts >= self.review.limits.nav_suspensions || self.budget_spent(now) {
                return self.say_all_flat(nav, &snap, fx);
            }
            let (req, effect) = self.text_fetch_effect(nav, offset, INTERACTIVE_CLASS);
            return Step::Suspend {
                what: What::Text {
                    req,
                    node: nav,
                    offset,
                    hint: text_line,
                },
                effect: Box::new(effect),
                wait: INTERACTIVE_WAIT,
            };
        }
        self.review.line_say_all = None;
        self.review.text_say_all = Some(super::text::TextSayAll::new(
            nav,
            self.epoch.current(),
            offset,
            text_line,
        ));
        self.review_say_all_pump(fx);
        Step::Done
    }

    /// `info.read_window` (ADR-0035 2.7): say-all over the Document from its top, or the
    /// Screen model of the cursor's surface from the top.
    fn exec_read_window(&mut self, attempts: u8, now: Instant, fx: &mut ReaderEffects) -> Step {
        let Some(cur) = self.cursor_or_enter(fx) else {
            return Step::Done;
        };
        if cur.nav.is_desktop() {
            self.say(t(M::ReviewUnavailable), fx);
            return Step::Done;
        }
        if cur.kind() == ReviewKind::Document
            || cur.nav.is_doc()
            || (cur.kind() == ReviewKind::Screen && self.doc_ref_for(cur.nav).is_some())
        {
            if let Some(model) = self.doc_source_model(cur.nav) {
                if model.total_lines() == 0 {
                    self.say(t(M::WordBlank), fx);
                    return Step::Done;
                }
                return self.start_line_say_all(LineSayAllSource::Document(model), 0, fx);
            }
            if cur.kind() == ReviewKind::Document || cur.nav.is_doc() {
                return self.doc_lost(&cur, fx);
            }
        }
        let Some(nav) = cur.nav.node() else {
            self.say(t(M::ReviewUnavailable), fx);
            return Step::Done;
        };
        let model = match self.screen_say_model(nav, attempts, fx) {
            Ok(m) => m,
            Err(step) => return step,
        };
        if model.lines.is_empty() {
            self.say(t(M::WordBlank), fx);
            return Step::Done;
        }
        let _ = now;
        self.start_line_say_all(LineSayAllSource::Screen(model), 0, fx)
    }

    /// The Screen model a say-all reads for `nav`: the terminal's held screen when tracked, the
    /// current/rebuilt surface model otherwise (suspending on a build or ancestry fetch).
    fn screen_say_model(
        &mut self,
        nav: NodeKey,
        attempts: u8,
        fx: &mut ReaderEffects,
    ) -> Result<Arc<LineModel>, Step> {
        if attempts == 0 {
            if let Some(snap) = self.term_untracked_focus(nav) {
                self.term_adopt(&snap, fx);
                return Err(self.term_wait());
            }
            if self.term_review_untrusted(nav, fx) && self.term_snapshot(nav).is_none() {
                return Err(self.term_wait());
            }
        }
        let picked = match self.term_review_model(nav, self.now, fx) {
            Some(m) => Pick::Ready(m, true),
            None => self.pick_model(nav),
        };
        match picked {
            Pick::Ready(m, _) => Ok(m),
            Pick::Build(s) => {
                if attempts >= self.review.limits.nav_suspensions {
                    self.say(t(M::ReviewUnavailable), fx);
                    Err(Step::Done)
                } else {
                    Err(self.build_suspend(s, None, None))
                }
            }
            Pick::Ancestry(op) => {
                if attempts >= self.review.limits.nav_suspensions {
                    self.say(t(M::ReviewUnavailable), fx);
                    Err(Step::Done)
                } else {
                    Err(self.nav_suspend(op))
                }
            }
            Pick::Gone => {
                self.review.counters.review_surface_gone += 1;
                self.on_mode(ModeMsg::ExitReview, fx);
                Err(Step::Done)
            }
        }
    }

    /// Start a say-all over the lines of a Screen or Document source at `from`.
    fn start_line_say_all(
        &mut self,
        source: LineSayAllSource,
        from: u32,
        fx: &mut ReaderEffects,
    ) -> Step {
        let total = match &source {
            LineSayAllSource::Screen(m) => u32::try_from(m.lines.len()).unwrap_or(u32::MAX),
            LineSayAllSource::Document(m) => m.total_lines(),
        };
        if total == 0 {
            self.say(t(M::WordBlank), fx);
            return Step::Done;
        }
        self.review.text_say_all = None;
        self.review.line_say_all = Some(LineSayAll {
            source,
            epoch: self.epoch.current(),
            next_line: from.min(total.saturating_sub(1)),
            active: SmallVec::new(),
            started: false,
        });
        self.line_say_all_pump(fx);
        Step::Done
    }

    /// Whether line `line` of `source` carries secret content now (R5-2).
    fn line_say_all_line_secret(&self, source: &LineSayAllSource, line: u32) -> bool {
        match source {
            LineSayAllSource::Screen(m) => {
                if line as usize >= m.lines.len() {
                    return false;
                }
                self.line_secret_or_gone_now(m, line as usize)
            }
            LineSayAllSource::Document(m) => m.line_data(line).is_some_and(|l| {
                m.with_doc(|d| {
                    l.zones
                        .iter()
                        .any(|z| crate::speakable::secret(d, z.target))
                })
            }),
        }
    }

    /// Drop the line say-all, its cached model, and cancel queued speech when secret content
    /// reached it (R5-2).
    fn abort_line_say_all_secret(&mut self) {
        let source = self.review.line_say_all.take().map(|s| s.source);
        if let Some(source) = source {
            match source {
                LineSayAllSource::Screen(m) => {
                    if self.review.cur.as_ref().is_some_and(|c| c.id == m.id) {
                        self.review.cur = None;
                    }
                    if self.review.prev.as_ref().is_some_and(|c| c.id == m.id) {
                        self.review.prev = None;
                    }
                    if self.review.held.as_ref().is_some_and(|c| c.id == m.id) {
                        self.review.held = None;
                    }
                }
                LineSayAllSource::Document(m) => {
                    if self.review.doc.as_ref().is_some_and(|d| d.doc == m.doc) {
                        self.review.doc = None;
                    }
                }
            }
        }
        self.epoch.advance();
    }

    /// Check the active and next lines of a running line say-all for secret content (R5-2).
    fn check_line_say_all_secret(&mut self) {
        let Some(state) = self.review.line_say_all.as_ref() else {
            return;
        };
        if self.epoch.current() != state.epoch {
            self.review.line_say_all = None;
            return;
        }
        let source = state.source.clone();
        let lines: SmallVec<[u32; 6]> = state
            .active
            .iter()
            .map(|(_, line)| *line)
            .chain(std::iter::once(state.next_line))
            .collect();
        if lines
            .into_iter()
            .any(|line| self.line_say_all_line_secret(&source, line))
        {
            self.abort_line_say_all_secret();
        }
    }

    fn line_say_all_pump(&mut self, fx: &mut ReaderEffects) {
        let mut skipped = 0u32;
        loop {
            let Some(state) = self.review.line_say_all.as_ref() else {
                return;
            };
            if state.active.len() >= crate::text::say_all::LOOK_AHEAD {
                return;
            }
            if self.epoch.current() != state.epoch {
                self.review.line_say_all = None;
                return;
            }
            let epoch = state.epoch;
            let next = state.next_line;
            let source = state.source.clone();
            let total = match &source {
                LineSayAllSource::Screen(m) => u32::try_from(m.lines.len()).unwrap_or(u32::MAX),
                LineSayAllSource::Document(m) => m.total_lines(),
            };
            if next >= total {
                if state.active.is_empty() {
                    self.review.line_say_all = None;
                }
                return;
            }
            if self.line_say_all_line_secret(&source, next) {
                self.abort_line_say_all_secret();
                return;
            }
            let text: Arc<str> = match &source {
                LineSayAllSource::Screen(m) => {
                    let Some(l) = m.lines.get(next as usize) else {
                        self.review.line_say_all = None;
                        return;
                    };
                    Arc::clone(&l.text)
                }
                LineSayAllSource::Document(m) => {
                    let Some(l) = m.line_data(next) else {
                        self.review.line_say_all = None;
                        return;
                    };
                    Arc::clone(&l.text)
                }
            };
            if let Some(s) = self.review.line_say_all.as_mut() {
                s.next_line = next.saturating_add(1);
            }
            if text.trim().is_empty() {
                skipped = skipped.saturating_add(1);
                if skipped >= SAY_ALL_BLANK_SCAN {
                    fx.push(ReaderEffect::ArmTimer(self.now + Duration::from_millis(1)));
                    return;
                }
                continue;
            }
            let id = self.utt_id();
            let spoken = self
                .text
                .verbalizer
                .unit(&text, How::Text, &self.verbalize_opts());
            let first = !self.review.line_say_all.as_ref().is_some_and(|s| s.started);
            let mut u = crate::present::message(&spoken, id, epoch);
            u.prio = Prio::Text;
            if let Some(s) = self.review.line_say_all.as_mut() {
                s.started = true;
                s.active.push((id, next));
            }
            fx.push(ReaderEffect::SayAllChunk {
                intent: Box::new(SpeechIntent { utterance: u }),
                first,
            });
        }
    }

    fn say_all_flat(&mut self, nav: NodeKey, snap: &NodeSnapshot, fx: &mut ReaderEffects) -> Step {
        self.review.mark_text_failed(nav);
        if self.review.text.as_ref().is_some_and(|m| m.node == nav) {
            self.review.text = None;
        }
        self.review_text_reset_pos(nav);
        let text = zone::flat_text(snap);
        let said = if text.trim().is_empty() {
            t(M::WordBlank)
        } else {
            &text
        };
        self.say(said, fx);
        Step::Done
    }

    fn review_say_all_pump(&mut self, fx: &mut ReaderEffects) {
        loop {
            let Some(state) = self.review.text_say_all.as_ref() else {
                return;
            };
            if !state.has_room() {
                return;
            }
            let node = state.node;
            let epoch = state.epoch;
            if self.node_secret_or_gone_now(node) {
                self.drop_secret_text(node, true);
                return;
            }
            let first_line = !state.started;
            let offset = state.next_offset;
            let Some(model) = self.review.text.as_ref().filter(|m| m.node == node) else {
                self.review.text_say_all = None;
                return;
            };
            let found = if first_line {
                model.line_containing(offset)
            } else {
                model.line_starting_at(offset)
            };
            let Some((abs, line)) = found else {
                let at_end = model.at_end();
                if at_end {
                    self.review.text_say_all = None;
                    return;
                }
                let (req, effect) = self.text_fetch_effect(node, offset, PREFETCH_CLASS);
                if let Some(s) = self.review.text_say_all.as_mut() {
                    s.pending_fetch = Some(req);
                }
                fx.push(effect);
                return;
            };
            let end_offset = model.next_line_offset(&line);
            let next_line = abs.map(|a| a.saturating_add(1));
            if line.text.trim().is_empty() {
                if let Some(s) = self.review.text_say_all.as_mut() {
                    s.next_offset = end_offset;
                    s.next_line = next_line;
                }
                continue;
            }
            let id = self.utt_id();
            let spoken = self
                .text
                .verbalizer
                .unit(&line.text, How::Text, &self.verbalize_opts());
            let first = !self.review.text_say_all.as_ref().is_some_and(|s| s.started);
            let mut u = crate::present::message(&spoken, id, epoch);
            u.prio = Prio::Text;
            if let Some(s) = self.review.text_say_all.as_mut() {
                s.started = true;
                s.next_offset = end_offset;
                s.next_line = next_line;
                s.active.push(id);
            }
            fx.push(ReaderEffect::SayAllChunk {
                intent: Box::new(SpeechIntent { utterance: u }),
                first,
            });
        }
    }

    fn review_text_progress(&mut self, p: &gorca_speech::LaneProgress, fx: &mut ReaderEffects) {
        if matches!(p, gorca_speech::LaneProgress::Stopped(_)) {
            // A stop is a user stop or a newer utterance replacing the reading: say-all ends.
            self.review.text_say_all = None;
            self.review.line_say_all = None;
            if matches!(&self.review.op, OpState::Pending(p)
                if matches!(p.cmd, RCmd::SayAll | RCmd::ReadWindow))
            {
                self.abandon_pending();
            }
            return;
        }
        if let Some(node) = self.review.text_say_all.as_ref().map(|s| s.node)
            && self.node_secret_or_gone_now(node)
        {
            self.drop_secret_text(node, true);
            return;
        }
        if let Some(state) = self.review.text_say_all.as_mut() {
            if let gorca_speech::LaneProgress::Ended(id) = p
                && let Some(pos) = state.active.iter().position(|x| x == id)
            {
                state.active.remove(pos);
            }
            if self.epoch.current() != state.epoch {
                self.review.text_say_all = None;
            }
        }
        if let Some(state) = self.review.line_say_all.as_mut() {
            if let gorca_speech::LaneProgress::Ended(id) = p
                && let Some(pos) = state.active.iter().position(|(x, _)| x == id)
            {
                state.active.remove(pos);
            }
            if self.epoch.current() != state.epoch {
                self.review.line_say_all = None;
            }
        }
        self.check_line_say_all_secret();
        if self.review.text_say_all.is_some() {
            self.review_say_all_pump(fx);
        }
        if self.review.line_say_all.is_some() {
            self.line_say_all_pump(fx);
        }
    }

    // ---- S-14 commands: selection, surfaces, where, marks ----------------------------------

    fn alloc_text_req(&mut self) -> TextReqId {
        self.text.next_req = self.text.next_req.wrapping_add(1);
        TextReqId(self.text.next_req)
    }

    /// The surface and application a cursor belongs to (for copy marks and location reports).
    fn cursor_surface_app(&self, cur: &ReviewCursor) -> Option<(NodeKey, AppId)> {
        match cur.nav {
            ReviewNode::Node(k) => Some((self.surface_of(k).unwrap_or(k), k.app)),
            ReviewNode::Doc { doc, .. } => {
                let h = self.web.as_ref()?.docs.get(doc)?;
                let surface = self
                    .review
                    .doc
                    .as_ref()
                    .filter(|m| m.doc == doc)
                    .map_or(h.root, |m| m.surface);
                Some((surface, h.app))
            }
            ReviewNode::Desktop => None,
        }
    }

    fn surface_label(&self, surface: NodeKey) -> Option<String> {
        let Lookup::Hit(v) = self.dir.view(surface) else {
            return None;
        };
        let entry = entry_of(&v.snap);
        if let Some(name) = entry.name.as_deref().filter(|n| !n.is_empty()) {
            return Some(name.to_owned());
        }
        let web = self.snap_is_web(&v.snap);
        Some(zone::role_word(&v.snap, web).to_owned())
    }

    fn cursor_surface_label(&self, cur: &ReviewCursor) -> Option<String> {
        let (surface, _) = self.cursor_surface_app(cur)?;
        self.surface_label(surface)
    }

    fn doc_title(&self, doc: DocId) -> Option<String> {
        let h = self.web.as_ref()?.docs.get(doc)?;
        h.read.with(|d| {
            d.root()
                .and_then(|r| d.node(r))
                .and_then(|v| v.name)
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
        })
    }

    /// Vertical percentage of `node` inside its surface window (0..=100), from mirror bounds.
    fn bounds_percent(&self, node: NodeKey) -> Option<u32> {
        let Lookup::Hit(v) = self.dir.view(node) else {
            return None;
        };
        let obj = v.snap.bounds()?;
        let surface = self.surface_of(node).unwrap_or(node);
        let win = if surface == node {
            obj
        } else {
            let Lookup::Hit(sv) = self.dir.view(surface) else {
                return None;
            };
            sv.snap.bounds()?
        };
        if win.h == 0 {
            return None;
        }
        let obj_mid = i64::from(obj.y) + i64::from(obj.h) / 2;
        let rel = obj_mid - i64::from(win.y);
        let pct = (rel * 100) / i64::from(win.h);
        Some(u32::try_from(pct.clamp(0, 100)).unwrap_or(0))
    }

    /// Whether `model` belongs to `surface`. A terminal model's `surface` is its terminal node
    /// (the zones and model identity are the terminal), while marks and copy marks belong to
    /// the window surface; compare through the resolved surface for it.
    fn model_on_surface(&self, model: &LineModel, surface: NodeKey) -> bool {
        if model.source == LineSource::Terminal {
            self.surface_of(model.surface).unwrap_or(model.surface) == surface
        } else {
            model.surface == surface
        }
    }

    fn doc_pos_for_where(&self, cur: &ReviewCursor, model: &DocModel) -> Option<FlatPos> {
        match cur.pos {
            ReviewPos::Document(Some(p)) | ReviewPos::Screen(Some(p)) if matches!(p.anchor.node, ZoneTarget::Doc { doc, .. } if doc == model.doc) => {
                if p.model == model.model {
                    Some(p)
                } else {
                    model.reanchor(&p.anchor, p.line).or(Some(p))
                }
            }
            ReviewPos::Object { .. } | ReviewPos::Screen(_) | ReviewPos::Document(_) => {
                self.doc_anchor_pos(model, cur.nav)
            }
        }
    }

    /// `review.where` (×2 adds the surface/window and, in Document, the page title).
    fn exec_where(&mut self, rep: u8, fx: &mut ReaderEffects) -> Step {
        let Some(cur) = self.cursor() else {
            self.say(t(M::ReviewNotActive), fx);
            return Step::Done;
        };
        if cur.nav.is_desktop() {
            self.say(t(M::ReviewNoLocation), fx);
            return Step::Done;
        }
        let mut base: Option<String> = None;
        let mut doc_id = None;
        let doc_model = if matches!(cur.kind(), ReviewKind::Document | ReviewKind::Screen) {
            self.doc_source_model(cur.nav)
        } else {
            None
        };
        if let Some(model) = doc_model {
            if let Some(p) = self.doc_pos_for_where(&cur, &model) {
                let (line, column) = doc_line_column(&model, &p);
                base = Some(msg!(ReviewWhereLine, line = line, column = column));
                doc_id = Some(model.doc);
            }
        } else if cur.kind() == ReviewKind::Screen {
            let by_id = match cur.pos {
                ReviewPos::Screen(Some(p)) => self
                    .review
                    .cur
                    .as_ref()
                    .filter(|m| m.id == p.model)
                    .or_else(|| self.review.prev.as_ref().filter(|m| m.id == p.model))
                    .or_else(|| self.review.held.as_ref().filter(|m| m.id == p.model))
                    .cloned(),
                ReviewPos::Object { .. } | ReviewPos::Screen(_) | ReviewPos::Document(_) => self
                    .review
                    .cur
                    .as_ref()
                    .filter(|m| {
                        cur.nav.node().is_some_and(|n| {
                            m.app == n.app && (m.surface == n || m.contains_node(n))
                        })
                    })
                    .cloned(),
            };
            if let Some(m) = by_id {
                let pos = match cur.pos {
                    ReviewPos::Screen(Some(p)) if p.model == m.id => Some(p),
                    ReviewPos::Object { .. } | ReviewPos::Screen(_) | ReviewPos::Document(_) => {
                        self.anchor_for_nav(&m, cur.nav)
                    }
                };
                if let Some(pos) = pos {
                    let col = super::marks::line_column(&m, &pos);
                    base = Some(msg!(
                        ReviewWhereLine,
                        line = pos.line.saturating_add(1),
                        column = col.saturating_add(1)
                    ));
                }
            }
        } else if cur.kind() == ReviewKind::Object
            && let ReviewNode::Node(nav) = cur.nav
            && let ReviewPos::Object { offset, .. } = cur.pos
        {
            if let Some(m) = self.review.text.as_ref().filter(|m| m.node == nav)
                && let Some((line, column)) = m.where_at(offset)
            {
                base = Some(msg!(ReviewWhereLine, line = line, column = column));
            }
            if base.is_none()
                && let Some(percent) = self.bounds_percent(nav)
            {
                base = Some(msg!(ReviewWhereObject, percent = percent));
            }
        }
        let Some(base) = base else {
            self.say(t(M::ReviewNoLocation), fx);
            return Step::Done;
        };
        if rep < 2 {
            self.say(&base, fx);
            self.braille_info_text(&base, fx);
            return Step::Done;
        }
        let mut parts = vec![base];
        if let Some(label) = self.cursor_surface_label(&cur)
            && !parts.iter().any(|p| p == &label)
        {
            parts.push(label);
        }
        if let Some(doc) = doc_id
            && let Some(title) = self.doc_title(doc)
            && !parts.iter().any(|p| p == &title)
        {
            parts.push(title);
        }
        let text = parts.join(", ");
        self.say(&text, fx);
        self.braille_info_text(&text, fx);
        Step::Done
    }

    /// The caret/focus location of a tracked terminal screen: line and column (1-based) from
    /// its snapshot caret. Returns the sentence and the window surface for the repeat label.
    fn caret_where_terminal(&self, node: NodeKey) -> Option<(String, NodeKey)> {
        let snap = self.term_snapshot(node)?;
        let rows = gorca_ext_api::terminal::Rows::new(&snap.text);
        let (row, col) = rows.locate(snap.caret);
        let line = u32::try_from(row).unwrap_or(u32::MAX).saturating_add(1);
        let column = col.saturating_add(1);
        let surface = self.surface_of(node).unwrap_or(node);
        Some((msg!(ReviewWhereLine, line = line, column = column), surface))
    }

    /// The focus object's vertical percentage in its window, from `obj` bounds (fresh reply)
    /// or the mirror's snapshot.
    fn caret_where_percent(
        &self,
        node: NodeKey,
        obj: Option<gorca_model::Rect>,
    ) -> Option<(String, NodeKey)> {
        let Lookup::Hit(v) = self.dir.view(node) else {
            return None;
        };
        let obj = obj.or_else(|| v.snap.bounds())?;
        let surface = self.surface_of(node).unwrap_or(node);
        let win = if surface == node {
            obj
        } else {
            let Lookup::Hit(sv) = self.dir.view(surface) else {
                return None;
            };
            sv.snap.bounds()?
        };
        if win.h == 0 {
            return None;
        }
        let obj_mid = i64::from(obj.y) + i64::from(obj.h) / 2;
        let rel = obj_mid - i64::from(win.y);
        let pct = (rel * 100) / i64::from(win.h);
        let percent = u32::try_from(pct.clamp(0, 100)).unwrap_or(0);
        Some((msg!(ReviewWhereObject, percent = percent), surface))
    }

    fn say_caret_where(
        &mut self,
        base: String,
        surface: Option<NodeKey>,
        rep: u8,
        fx: &mut ReaderEffects,
    ) {
        if rep < 2 {
            self.say(&base, fx);
            self.braille_info_text(&base, fx);
            return;
        }
        let mut text = base;
        if let Some(label) = surface.and_then(|s| self.surface_label(s)) {
            text.push_str(", ");
            text.push_str(&label);
        }
        self.say(&text, fx);
        self.braille_info_text(&text, fx);
    }

    /// `info.caret_where`: the caret's line/column from Text caret offsets or a terminal screen
    /// caret, or the focus object's position in its window from bounds. Missing focus bounds
    /// are read once (Interactive extents) and answered on the reply.
    fn exec_caret_where(&mut self, rep: u8, fx: &mut ReaderEffects) -> Step {
        if let Some(t) = self.text.caret.tracked()
            && let Some(off) = t.caret
        {
            let win = &t.win;
            if off >= win.base() && off <= win.end() {
                let rel = usize::try_from(off.saturating_sub(win.base())).unwrap_or(usize::MAX);
                let mut line = 1u32;
                let mut col = 1u32;
                for c in win.chars().iter().take(rel) {
                    if *c == '\n' {
                        line = line.saturating_add(1);
                        col = 1;
                    } else {
                        col = col.saturating_add(1);
                    }
                }
                let base = msg!(ReviewWhereLine, line = line, column = col);
                let surface = self.surface_of(t.root).unwrap_or(t.root);
                self.say_caret_where(base, Some(surface), rep, fx);
                return Step::Done;
            }
        }
        let Some(node) = self.current_node() else {
            self.say(t(M::ReviewNoLocation), fx);
            return Step::Done;
        };
        if let Some((base, surface)) = self.caret_where_terminal(node) {
            self.say_caret_where(base, Some(surface), rep, fx);
            return Step::Done;
        }
        if let Some((base, surface)) = self.caret_where_percent(node, None) {
            self.say_caret_where(base, Some(surface), rep, fx);
            return Step::Done;
        }
        // The focus snapshot often carries no extents (PRESENT excludes BOUNDS); read them
        // once rather than refusing a location the application can answer.
        let have_bounds =
            matches!(self.dir.view(node), Lookup::Hit(v) if v.snap.bounds().is_some());
        if !have_bounds {
            self.ask_caret_where_bounds(node, rep, fx);
            return Step::Done;
        }
        self.say(t(M::ReviewNoLocation), fx);
        Step::Done
    }

    /// Finish `info.caret_where` after the one Interactive bounds reply (or its failure).
    pub(crate) fn answer_caret_where(
        &mut self,
        rep: u8,
        fresh: Option<&Arc<NodeSnapshot>>,
        fx: &mut ReaderEffects,
    ) {
        let node = fresh.map(|s| s.key()).or_else(|| self.current_node());
        if let Some(node) = node
            && let Some((base, surface)) = self.caret_where_terminal(node)
        {
            self.say_caret_where(base, Some(surface), rep, fx);
            return;
        }
        if let Some(node) = node
            && let Some((base, surface)) =
                self.caret_where_percent(node, fresh.and_then(|s| s.bounds()))
        {
            self.say_caret_where(base, Some(surface), rep, fx);
            return;
        }
        self.say(t(M::ReviewNoLocation), fx);
    }

    /// `review.start_of_selection` / `end_of_selection` (ADR-0035 2.8): only moves the review
    /// cursor; Document uses the browse virtual selection, Text asks `TextQuery::Selections`.
    fn exec_selection(
        &mut self,
        end: bool,
        rep: u8,
        attempts: u8,
        now: Instant,
        fx: &mut ReaderEffects,
    ) -> Step {
        let Some(cur) = self.cursor_or_enter(fx) else {
            return Step::Done;
        };
        if cur.nav.is_desktop() {
            self.say(t(M::ReviewNoSelection), fx);
            return Step::Done;
        }
        if cur.kind() == ReviewKind::Document || cur.nav.is_doc() {
            let Some((doc, _)) = self.doc_ref_for(cur.nav) else {
                return self.doc_lost(&cur, fx);
            };
            let Some(model) = self.doc_model_for(doc) else {
                return self.doc_lost(&cur, fx);
            };
            let sel = self.web.as_ref().and_then(|b| {
                if b.mode.doc() == Some(doc) || b.active == Some(doc) {
                    b.sel
                } else {
                    None
                }
            });
            let Some((a, b)) = sel else {
                self.say(t(M::ReviewNoSelection), fx);
                return Step::Done;
            };
            let (lo, hi) = (a.min(b), a.max(b));
            if lo == hi {
                self.say(t(M::ReviewNoSelection), fx);
                return Step::Done;
            }
            let off = if end { hi.saturating_sub(1) } else { lo };
            let Some(pos) = model.pos_for_flat(off) else {
                self.say(t(M::ReviewNoSelection), fx);
                return Step::Done;
            };
            self.review.doc = Some(model);
            let nav = match pos.anchor.node {
                ZoneTarget::Doc { doc: d, node } if d == doc => ReviewNode::Doc { doc, node },
                ZoneTarget::Node(_) | ZoneTarget::Doc { .. } => cur.nav,
            };
            self.set_cursor(ReviewCursor {
                nav,
                pos: ReviewPos::Document(Some(pos)),
            });
            return self.exec_flat(FlatMove::CurLine, rep, attempts, now, fx);
        }
        if cur.kind() == ReviewKind::Object {
            let (ReviewNode::Node(node), ReviewPos::Object { .. }) = (cur.nav, cur.pos) else {
                self.say(t(M::ReviewNoSelection), fx);
                return Step::Done;
            };
            let snap = match self.dir.view(node) {
                Lookup::Hit(v) => v.snap,
                Lookup::Miss => {
                    if attempts >= self.review.limits.nav_suspensions {
                        self.say(t(M::ReviewNotResponding), fx);
                        return Step::Done;
                    }
                    return self.nav_suspend(NavOp::Node { node });
                }
                Lookup::Gone => {
                    self.say(t(M::ReviewObjectGone), fx);
                    return Step::Done;
                }
            };
            let entry = entry_of(&snap);
            if snap.is_sensitive() || crate::present::node::is_secret(&entry, &snap) {
                self.say(t(M::ReviewNoSelection), fx);
                return Step::Done;
            }
            let has_model = self.review.text.as_ref().is_some_and(|m| m.node == node);
            if !has_model
                && (self.review.text_failed.contains(&node) || !collect::wants_lines(&snap))
            {
                self.say(t(M::ReviewNoSelection), fx);
                return Step::Done;
            }
            let req = self.alloc_text_req();
            let effect = ReaderEffect::TextFetch {
                req,
                op: crate::text::TextOp::Selections { node },
                class: BudgetClass::Interactive,
                epoch: self.epoch.current(),
            };
            return Step::Suspend {
                what: What::Selection { req, node, end },
                effect: Box::new(effect),
                wait: INTERACTIVE_WAIT,
            };
        }
        self.say(t(M::ReviewNoSelection), fx);
        Step::Done
    }

    /// `review.move_focus` ×2 (ADR-0035 2.6): the browse cursor in Document, the caret offset in
    /// a text object, otherwise "no editable".
    fn exec_move_focus(&mut self, rep: u8, fx: &mut ReaderEffects) -> Step {
        if rep < 2 {
            return self.exec_act(ActStage::Focus, fx);
        }
        let Some(cur) = self.cursor() else {
            self.say(t(M::ReviewNotActive), fx);
            return Step::Done;
        };
        if cur.nav.is_desktop() {
            self.say(t(M::ReviewNoEditable), fx);
            return Step::Done;
        }
        if cur.kind() == ReviewKind::Document || cur.nav.is_doc() {
            let Some((doc, _)) = self.doc_ref_for(cur.nav) else {
                return self.doc_lost(&cur, fx);
            };
            let Some(model) = self.doc_model_for(doc) else {
                return self.doc_lost(&cur, fx);
            };
            let pos = self.doc_pos_for_where(&cur, &model);
            let Some(pos) = pos else {
                self.say(t(M::ReviewNoEditable), fx);
                return Step::Done;
            };
            let off = model.flat_origin(&pos);
            let node = self
                .web
                .as_ref()
                .and_then(|b| b.docs.get(doc))
                .and_then(|h| {
                    h.read.with(|d| {
                        d.at_offset(off)
                            .map(|(id, _)| id)
                            .or_else(|| match pos.anchor.node {
                                ZoneTarget::Doc { doc: d, node } if d == doc => Some(node),
                                ZoneTarget::Node(_) | ZoneTarget::Doc { .. } => None,
                            })
                    })
                });
            if let Some(node) = node {
                let now = self.now;
                self.web_set_cursor(doc, crate::mode::WebCursor { node, local: 0 }, off, now);
            }
            return Step::Done;
        }
        if let (ReviewNode::Node(nav), ReviewPos::Object { offset, .. }) = (cur.nav, cur.pos) {
            let snap = match self.dir.view(nav) {
                Lookup::Hit(v) => v.snap,
                Lookup::Miss | Lookup::Gone => {
                    self.say(t(M::ReviewNoEditable), fx);
                    return Step::Done;
                }
            };
            let entry = entry_of(&snap);
            let secret = snap.is_sensitive() || crate::present::node::is_secret(&entry, &snap);
            let has_model = self.review.text.as_ref().is_some_and(|m| m.node == nav);
            let capable = !secret
                && (has_model
                    || (!self.review.text_failed.contains(&nav) && collect::wants_lines(&snap)));
            if capable {
                let req = self.alloc_text_req();
                let effect = ReaderEffect::TextFetch {
                    req,
                    op: crate::text::TextOp::SetCaret { node: nav, offset },
                    class: BudgetClass::Interactive,
                    epoch: self.epoch.current(),
                };
                return Step::Suspend {
                    what: What::MoveCaret {
                        req,
                        node: nav,
                        offset,
                    },
                    effect: Box::new(effect),
                    wait: INTERACTIVE_WAIT,
                };
            }
        }
        self.say(t(M::ReviewNoEditable), fx);
        Step::Done
    }

    /// `review.next_surface` / `review.prev_surface`: move to a sibling surface root, wrapping
    /// once (object navigation only; screen review stays per surface).
    fn exec_surface(&mut self, next: bool, attempts: u8, fx: &mut ReaderEffects) -> Step {
        let Some(cur) = self.cursor_or_enter(fx) else {
            return Step::Done;
        };
        let current = match cur.nav {
            ReviewNode::Node(k) => {
                super::desktop::surface_containing(&self.dir, k).or_else(|| self.surface_of(k).ok())
            }
            ReviewNode::Doc { doc, .. } => self
                .review
                .doc
                .as_ref()
                .filter(|m| m.doc == doc)
                .map(|m| m.surface),
            ReviewNode::Desktop => None,
        };
        let Some(target) = super::desktop::step_surface(&self.dir, current, next, true) else {
            self.say(t(M::ReviewUnavailable), fx);
            return Step::Done;
        };
        let kind = if cur.nav.is_desktop() {
            ReviewKind::Object
        } else {
            let want = cur.kind();
            if self.live_kind_avail(ReviewNode::Node(target)).has(want) {
                want
            } else {
                ReviewKind::Object
            }
        };
        self.set_cursor(ReviewCursor::at(ReviewNode::Node(target), kind));
        self.speak_object(target, 1, attempts, fx)
    }

    fn mark_alive(&self, mark: &marks::CopyMark) -> bool {
        if self.dir.handle(mark.app).is_none()
            || matches!(self.dir.view(mark.surface), Lookup::Gone)
        {
            return false;
        }
        match mark.target {
            ZoneTarget::Node(k) => !matches!(self.dir.view(k), Lookup::Gone),
            ZoneTarget::Doc { doc, node } => {
                let Some(h) = self.web.as_ref().and_then(|b| b.docs.get(doc)) else {
                    return false;
                };
                h.read.with(|d| d.is_attached(node))
            }
        }
    }

    /// Build a Document copy mark at the cursor, or `None` when there is no position.
    fn doc_mark_at(
        &mut self,
        cur: &ReviewCursor,
        surface: NodeKey,
        app: AppId,
    ) -> Option<marks::CopyMark> {
        let (doc, _) = self.doc_ref_for(cur.nav)?;
        let model = self.doc_model_for(doc)?;
        let p = self.doc_pos_for_where(cur, &model)?;
        Some(marks::CopyMark {
            surface,
            app,
            target: p.anchor.node,
            offset: model.flat_origin(&p),
            line_hash: p.anchor.line_hash,
            model: Some(p.model),
            column: doc_line_column(&model, &p).1.saturating_sub(1),
        })
    }

    /// `review.copy_mark`: place the start mark at the review cursor (memory only).
    fn exec_copy_mark(&mut self, fx: &mut ReaderEffects) -> Step {
        let Some(cur) = self.cursor() else {
            self.say(t(M::ReviewNotActive), fx);
            return Step::Done;
        };
        if cur.nav.is_desktop() {
            self.say(t(M::ReviewNoLocation), fx);
            return Step::Done;
        }
        let Some((surface, app)) = self.cursor_surface_app(&cur) else {
            self.say(t(M::ReviewNoLocation), fx);
            return Step::Done;
        };
        let mark = match cur.nav {
            ReviewNode::Doc { .. } => self.doc_mark_at(&cur, surface, app),
            ReviewNode::Node(nav) => match cur.kind() {
                ReviewKind::Document => self.doc_mark_at(&cur, surface, app),
                ReviewKind::Screen => {
                    if let Some(mark) = self.doc_mark_at(&cur, surface, app) {
                        Some(mark)
                    } else {
                        let p = match cur.pos {
                            ReviewPos::Screen(Some(p)) => Some(p),
                            ReviewPos::Object { .. }
                            | ReviewPos::Screen(_)
                            | ReviewPos::Document(_) => self
                                .review
                                .cur
                                .as_ref()
                                .filter(|m| m.app == nav.app && self.model_on_surface(m, surface))
                                .and_then(|m| self.anchor_for_nav(m, cur.nav)),
                        };
                        p.map(|p| marks::CopyMark {
                            surface,
                            app,
                            target: p.anchor.node,
                            offset: p.offset,
                            line_hash: p.anchor.line_hash,
                            model: Some(p.model),
                            column: 0,
                        })
                    }
                }
                ReviewKind::Object => {
                    let offset = match cur.pos {
                        ReviewPos::Object { offset, .. } => offset,
                        ReviewPos::Screen(_) | ReviewPos::Document(_) => 0,
                    };
                    let (line_hash, column) = self
                        .review
                        .text
                        .as_ref()
                        .filter(|m| m.node == nav)
                        .and_then(|m| m.line_containing(offset))
                        .map_or((0, 0), |(_, l)| {
                            (hash_line(&l.text), offset.saturating_sub(l.range.start))
                        });
                    Some(marks::CopyMark {
                        surface,
                        app,
                        target: ZoneTarget::Node(nav),
                        offset,
                        line_hash,
                        model: None,
                        column,
                    })
                }
            },
            ReviewNode::Desktop => None,
        };
        let Some(mark) = mark else {
            self.say(t(M::ReviewNoLocation), fx);
            return Step::Done;
        };
        self.review.mark = Some(mark);
        if self.cmd.effective.report.review_marks {
            self.say(t(M::ReviewStartMarkSet), fx);
        }
        Step::Done
    }

    /// Position at the saved column inside Document line `line` (0-based; clamped to the last
    /// character), so a hash re-anchor keeps the marked column.
    fn doc_pos_at_column(model: &DocModel, line: u32, column: u32) -> Option<FlatPos> {
        if let Some(l) = model.line_data(line) {
            if l.zones.is_empty() {
                return model.pos_at(line, 0, 0);
            }
            let mut acc = 0u32;
            for (i, z) in l.zones.iter().enumerate() {
                let len = u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX);
                let end = acc.saturating_add(len);
                if column < end || i + 1 == l.zones.len() {
                    let off = column.saturating_sub(acc).min(len.saturating_sub(1));
                    if let Ok(zidx) = u16::try_from(i) {
                        return model.pos_at(line, zidx, off);
                    }
                    break;
                }
                acc = end.saturating_add(1);
            }
        }
        model.pos_at(line, 0, 0)
    }

    /// Re-anchor a Document mark in `model` by its scalar offset, then by its line hash (RA-1).
    fn doc_mark_pos(model: &DocModel, mark: &marks::CopyMark) -> Option<FlatPos> {
        if mark.model == Some(model.model)
            && let Some(p) = model.pos_for_flat(mark.offset)
            && model
                .line_data(p.line)
                .is_some_and(|l| hash_line(&l.text) == mark.line_hash)
        {
            return Some(p);
        }
        let lines = model.total_lines();
        if lines == 0 {
            return None;
        }
        let approx = model.pos_for_flat(mark.offset).map_or(0, |p| p.line);
        let mut found = None;
        for delta in 0..=64u32 {
            for line in [approx.checked_sub(delta), approx.checked_add(delta)]
                .into_iter()
                .flatten()
            {
                if line < lines
                    && let Some(l) = model.line_data(line)
                    && hash_line(&l.text) == mark.line_hash
                {
                    found = Some(line);
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let anchor = ZoneAnchor {
            node: mark.target,
            src_start: 0,
            y_mid: 0,
            line_hash: mark.line_hash,
        };
        found
            .and_then(|line| Self::doc_pos_at_column(model, line, mark.column))
            .or_else(|| model.reanchor(&anchor, approx))
            .or_else(|| model.pos_for_flat(mark.offset))
    }

    fn announce_mark_moved(&mut self) {
        if self.cmd.effective.report.review_marks {
            self.review.pending_phrase = Some(t(M::ReviewMovedToMark));
        }
    }

    /// Re-anchor an Object Text mark through the cached `TextModel` by line hash, keeping its
    /// column; without a matching cached line the raw offset stands.
    fn object_mark_offset(&self, k: NodeKey, mark: &marks::CopyMark) -> u32 {
        let Some(model) = self.review.text.as_ref().filter(|m| m.node == k) else {
            return mark.offset;
        };
        if mark.line_hash == 0 {
            return mark.offset;
        }
        if let Some((_, line)) = model.line_containing(mark.offset)
            && hash_line(&line.text) == mark.line_hash
        {
            return mark.offset;
        }
        model
            .lines
            .iter()
            .filter(|l| hash_line(&l.text) == mark.line_hash)
            .min_by_key(|l| l.range.start.abs_diff(mark.offset))
            .map_or(mark.offset, |l| {
                let len = u32::try_from(l.text.chars().count()).unwrap_or(u32::MAX);
                l.range
                    .start
                    .saturating_add(mark.column.min(len.saturating_sub(1)))
            })
    }

    /// `review.to_mark`: move the review cursor to the start mark, re-anchored like RA-1.
    fn exec_to_mark(
        &mut self,
        rep: u8,
        attempts: u8,
        now: Instant,
        fx: &mut ReaderEffects,
    ) -> Step {
        let Some(mark) = self.review.mark else {
            self.say(t(M::ReviewMarkGone), fx);
            return Step::Done;
        };
        if !self.mark_alive(&mark) {
            self.review.mark = None;
            self.say(t(M::ReviewMarkGone), fx);
            return Step::Done;
        }
        let cur = self.cursor();
        match mark.target {
            ZoneTarget::Doc { doc, node } => {
                let Some(mut model) = self.doc_model_for(doc) else {
                    self.review.mark = None;
                    self.say(t(M::ReviewMarkGone), fx);
                    return Step::Done;
                };
                if model.live_revision() != model.seen_rev {
                    model.adopt_revision();
                }
                let Some(pos) = Self::doc_mark_pos(&model, &mark) else {
                    self.review.mark = None;
                    self.say(t(M::ReviewMarkGone), fx);
                    return Step::Done;
                };
                self.review.doc = Some(model);
                let nav = match pos.anchor.node {
                    ZoneTarget::Doc { doc: d, node: n } => ReviewNode::Doc { doc: d, node: n },
                    ZoneTarget::Node(_) => ReviewNode::Doc { doc, node },
                };
                let kind = match cur.map(|c| c.kind()) {
                    Some(ReviewKind::Screen) => ReviewKind::Screen,
                    _ => ReviewKind::Document,
                };
                let pos = match kind {
                    ReviewKind::Screen => ReviewPos::Screen(Some(pos)),
                    ReviewKind::Document | ReviewKind::Object => ReviewPos::Document(Some(pos)),
                };
                self.set_cursor(ReviewCursor { nav, pos });
                self.announce_mark_moved();
                self.exec_flat(FlatMove::CurLine, rep, attempts, now, fx)
            }
            ZoneTarget::Node(k) if mark.model.is_some() => {
                let model = self
                    .review
                    .cur
                    .clone()
                    .filter(|m| m.surface == mark.surface)
                    .or_else(|| {
                        self.review
                            .prev
                            .clone()
                            .filter(|m| m.surface == mark.surface)
                    })
                    .or_else(|| {
                        self.review
                            .held
                            .clone()
                            .filter(|m| m.surface == mark.surface)
                    });
                let anchored = model.and_then(|m| marks::screen_mark_pos(&m, &mark));
                self.set_cursor(ReviewCursor {
                    nav: ReviewNode::Node(k),
                    pos: ReviewPos::Screen(anchored),
                });
                self.announce_mark_moved();
                self.exec_flat(FlatMove::CurLine, rep, attempts, now, fx)
            }
            ZoneTarget::Node(k) => {
                let offset = self.object_mark_offset(k, &mark);
                self.set_cursor(ReviewCursor {
                    nav: ReviewNode::Node(k),
                    pos: ReviewPos::Object {
                        offset,
                        text_line: None,
                    },
                });
                self.announce_mark_moved();
                self.exec_flat(FlatMove::CurLine, rep, attempts, now, fx)
            }
        }
    }

    /// The current Screen position and model for a Screen copy mark.
    fn copy_screen(&self, cur: &ReviewCursor, mark: &marks::CopyMark) -> Option<marks::MarkText> {
        let mut models: Vec<Arc<LineModel>> = Vec::new();
        if let ReviewPos::Screen(Some(p)) = cur.pos {
            let by_pos = [
                self.review.cur.as_ref(),
                self.review.prev.as_ref(),
                self.review.held.as_ref(),
            ]
            .into_iter()
            .flatten()
            .find(|m| m.id == p.model && self.model_on_surface(m, mark.surface));
            if let Some(m) = by_pos {
                models.push(Arc::clone(m));
            }
        }
        for m in [
            self.review.cur.as_ref(),
            self.review.prev.as_ref(),
            self.review.held.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if self.model_on_surface(m, mark.surface)
                && m.by_node.contains_key(&mark.target)
                && !models.iter().any(|x| x.id == m.id)
            {
                models.push(Arc::clone(m));
            }
        }
        for model in models {
            let Some(mark_pos) = marks::screen_mark_pos(&model, mark) else {
                continue;
            };
            let pos = match cur.pos {
                ReviewPos::Screen(Some(p)) if p.model == model.id => Some(p),
                ReviewPos::Object { .. } | ReviewPos::Screen(_) | ReviewPos::Document(_) => {
                    self.anchor_for_nav(&model, cur.nav)
                }
            };
            if let Some(pos) = pos {
                return Some(marks::project_screen(&model, &mark_pos, &pos, &self.dir));
            }
        }
        None
    }

    /// `review.copy`: project the range between the start mark and the cursor through the
    /// ADR-0034/0021 rules and the one clipboard queue.
    fn exec_copy(&mut self, fx: &mut ReaderEffects) -> Step {
        let Some(mark) = self.review.mark else {
            self.say(t(M::ReviewMarkGone), fx);
            return Step::Done;
        };
        if !self.mark_alive(&mark) {
            self.review.mark = None;
            self.say(t(M::ReviewMarkGone), fx);
            return Step::Done;
        }
        let Some(cur) = self.cursor() else {
            self.say(t(M::ReviewNotActive), fx);
            return Step::Done;
        };
        if cur.nav.is_desktop() {
            self.say(t(M::ReviewNoLocation), fx);
            return Step::Done;
        }
        let Some((surface, app)) = self.cursor_surface_app(&cur) else {
            self.say(t(M::ReviewMarkOtherWindow), fx);
            return Step::Done;
        };
        if surface != mark.surface || app != mark.app {
            self.say(t(M::ReviewMarkOtherWindow), fx);
            return Step::Done;
        }
        let projected = match mark.target {
            ZoneTarget::Doc { doc: mdoc, .. } => {
                if cur.kind() == ReviewKind::Object {
                    None
                } else if let Some(model) = self.doc_source_model(cur.nav).filter(|m| m.doc == mdoc)
                {
                    let pos = self.doc_pos_for_where(&cur, &model);
                    match pos.and_then(|p| marks::doc_range(&model, &mark, &p)) {
                        Some((lo, hi)) => Some(marks::project_doc(&model, lo, hi)),
                        None => Some(marks::MarkText::Empty),
                    }
                } else {
                    self.review.mark = None;
                    self.say(t(M::ReviewMarkGone), fx);
                    return Step::Done;
                }
            }
            ZoneTarget::Node(_) if mark.model.is_some() => {
                if cur.kind() == ReviewKind::Screen {
                    self.copy_screen(&cur, &mark)
                        .or(Some(marks::MarkText::Empty))
                } else {
                    None
                }
            }
            ZoneTarget::Node(k) => {
                let same_node = cur.kind() == ReviewKind::Object
                    && matches!(cur.nav, ReviewNode::Node(nav) if nav == k);
                if !same_node {
                    None
                } else if self.node_secret_or_gone_now(k) {
                    Some(marks::MarkText::Empty)
                } else {
                    let cur_offset = match cur.pos {
                        ReviewPos::Object { offset, .. } => offset,
                        ReviewPos::Screen(_) | ReviewPos::Document(_) => 0,
                    };
                    if let Some(model) = self.review.text.as_ref().filter(|m| m.node == k) {
                        Some(marks::project_text(model, mark.offset, cur_offset))
                    } else if let Lookup::Hit(v) = self.dir.view(k) {
                        let text = zone::flat_text(&v.snap);
                        let chars: Vec<char> = text.chars().collect();
                        if chars.is_empty() {
                            Some(marks::MarkText::Empty)
                        } else {
                            let lo = (mark.offset.min(cur_offset) as usize)
                                .min(chars.len().saturating_sub(1));
                            let hi = (mark.offset.max(cur_offset) as usize)
                                .min(chars.len().saturating_sub(1));
                            Some(marks::MarkText::Text(chars[lo..=hi].iter().collect()))
                        }
                    } else {
                        Some(marks::MarkText::Empty)
                    }
                }
            }
        };
        let Some(projected) = projected else {
            self.say(t(M::ReviewMarkGone), fx);
            return Step::Done;
        };
        match projected {
            marks::MarkText::Text(text) => self.copy_text_to_clipboard(&text, fx),
            marks::MarkText::Empty => self.say_error(t(M::ClipboardNothingToCopy), fx),
            marks::MarkText::TooLarge => self.say_error(t(M::ClipboardCopyFailed), fx),
        }
        Step::Done
    }

    // ---- text line source: small helpers ---------------------------------------------------

    fn exec_mode_switch(
        &mut self,
        next: bool,
        rep: u8,
        attempts: u8,
        now: Instant,
        fx: &mut ReaderEffects,
    ) -> Step {
        let Some(cur) = self.cursor_or_enter(fx) else {
            return Step::Done;
        };
        if cur.nav.is_desktop() {
            self.set_cursor(ReviewCursor::at(ReviewNode::Desktop, ReviewKind::Object));
            self.review.pending_kind = Some(super::PendingKind {
                kind: ReviewKind::Object,
                epoch: self.epoch.current(),
            });
            return Step::Done;
        }
        let dir = if next { CycleDir::Next } else { CycleDir::Prev };
        let avail = self.live_kind_avail(cur.nav);
        let epoch = self.epoch.current();
        // A suspended mode switch resumes with its chosen target even when a queued key
        // advanced the epoch; the queued key runs after it and cycles from the new kind (M4).
        let resumed = self.review.switch_target.map(|(k, _)| k);
        let kind = resumed.unwrap_or_else(|| cycle_kind(cur.kind(), dir, avail));
        if resumed.is_none() {
            self.review.switch_target = Some((kind, epoch));
            if kind != cur.kind() {
                self.review.pending_kind = Some(super::PendingKind { kind, epoch });
            }
        }
        match kind {
            ReviewKind::Document => {
                if let Some(model) = self.doc_source_model(cur.nav) {
                    let target = match cur.nav {
                        ReviewNode::Doc { .. } => cur.nav,
                        ReviewNode::Node(_) | ReviewNode::Desktop => {
                            match self.doc_ref_for(cur.nav) {
                                Some((doc, node)) => ReviewNode::Doc { doc, node },
                                None => cur.nav,
                            }
                        }
                    };
                    let oldp = match cur.pos {
                        ReviewPos::Document(Some(p)) | ReviewPos::Screen(Some(p)) => Some(p),
                        ReviewPos::Object { .. }
                        | ReviewPos::Screen(_)
                        | ReviewPos::Document(_) => None,
                    };
                    let pos = oldp
                        .and_then(|p| {
                            if p.model == model.model {
                                Some(p)
                            } else if matches!(p.anchor.node, ZoneTarget::Doc { doc, .. } if doc == model.doc)
                            {
                                model.reanchor(&p.anchor, p.line)
                            } else {
                                None
                            }
                        })
                        .or_else(|| self.doc_anchor_pos(&model, target))
                        .or_else(|| model.pos_for_flat(0));
                    self.set_cursor(ReviewCursor {
                        nav: target,
                        pos: ReviewPos::Document(pos),
                    });
                    return self.exec_flat(FlatMove::CurLine, rep, attempts, now, fx);
                }
                self.say(t(M::ReviewUnavailable), fx);
                Step::Done
            }
            ReviewKind::Screen => {
                if cur.nav.is_doc() {
                    let p = match cur.pos {
                        ReviewPos::Document(Some(p)) | ReviewPos::Screen(Some(p)) => Some(p),
                        ReviewPos::Object { .. }
                        | ReviewPos::Screen(_)
                        | ReviewPos::Document(_) => None,
                    };
                    self.set_cursor(ReviewCursor {
                        nav: cur.nav,
                        pos: ReviewPos::Screen(p),
                    });
                    return self.exec_flat(FlatMove::CurLine, rep, attempts, now, fx);
                }
                let anchored = self
                    .review
                    .cur
                    .clone()
                    .filter(|m| cur.nav.node().is_some_and(|n| m.app == n.app))
                    .and_then(|m| self.anchor_for_nav(&m, cur.nav));
                self.set_cursor(ReviewCursor {
                    nav: cur.nav,
                    pos: ReviewPos::Screen(anchored),
                });
                self.exec_flat(FlatMove::CurLine, rep, attempts, now, fx)
            }
            ReviewKind::Object => {
                self.set_cursor(ReviewCursor::at(cur.nav, ReviewKind::Object));
                match cur.nav {
                    ReviewNode::Node(nav) => self.speak_object(nav, 1, attempts, fx),
                    ReviewNode::Doc { doc, node } => {
                        if self.doc_ref_for(cur.nav).is_some() {
                            self.speak_doc_node(doc, node, 1, fx)
                        } else {
                            let cur = self.cursor().unwrap_or(cur);
                            self.doc_lost(&cur, fx)
                        }
                    }
                    ReviewNode::Desktop => {
                        self.say(t(M::ReviewDesktop), fx);
                        Step::Done
                    }
                }
            }
        }
    }

    // ---- focus and actions --------------------------------------------------------------------

    fn exec_to_focus(&mut self, fx: &mut ReaderEffects) {
        // Document review: focus moves into the document at the review position (via the
        // browse cursor and DocAction::Focus on the focusable node; ADR-0035 2.6).
        if let Some(cur) = self.cursor()
            && (cur.nav.is_doc() || cur.kind() == ReviewKind::Document)
            && let Some((doc, head)) = self.doc_ref_for(cur.nav)
        {
            let at = match cur.pos {
                ReviewPos::Document(Some(p)) | ReviewPos::Screen(Some(p)) => match p.anchor.node {
                    ZoneTarget::Doc { doc: d, node } if d == doc => node,
                    ZoneTarget::Node(_) | ZoneTarget::Doc { .. } => head,
                },
                ReviewPos::Object { .. } | ReviewPos::Screen(_) | ReviewPos::Document(_) => head,
            };
            let target = self
                .web
                .as_ref()
                .and_then(|b| b.docs.get(doc))
                .and_then(|h| h.read.with(|d| focus_target(d, at).or(Some(at))));
            if let Some(target) = target {
                let (off, cursor) =
                    self.web
                        .as_ref()
                        .and_then(|b| b.docs.get(doc))
                        .map_or((0, None), |h| {
                            let off = h.read.with(|d| {
                                let base = doc_offset_of(d, target).unwrap_or(0);
                                let extra = match cur.pos {
                                    ReviewPos::Document(Some(p)) | ReviewPos::Screen(Some(p)) => {
                                        p.offset
                                    }
                                    ReviewPos::Object { .. }
                                    | ReviewPos::Screen(_)
                                    | ReviewPos::Document(_) => 0,
                                };
                                base.saturating_add(extra)
                                    .min(d.text_len().saturating_sub(1))
                            });
                            (
                                off,
                                Some(crate::mode::WebCursor {
                                    node: target,
                                    local: 0,
                                }),
                            )
                        });
                if let Some(c) = cursor {
                    let now = self.now;
                    self.web_set_cursor(doc, c, off, now);
                }
                fx.push(ReaderEffect::Web(WebEffect::Act {
                    doc,
                    node: target,
                    act: DocAction::Focus,
                }));
            }
            self.abandon_pending();
            if matches!(self.mode, Mode::Review { .. }) {
                self.on_mode(ModeMsg::ExitReview, fx);
            }
            return;
        }
        let node = self.current_node();
        self.abandon_pending();
        if matches!(self.mode, Mode::Review { .. }) {
            self.on_mode(ModeMsg::ExitReview, fx);
        }
        let Some(node) = node else {
            self.say_error(t(M::NoFocus), fx);
            return;
        };
        match self.dir.view(node) {
            Lookup::Hit(v) => {
                let id = self.utt_id();
                let epoch = self.epoch.current();
                let u = self
                    .build_focus(PresentContext::Focus, &v.snap, id, epoch, false)
                    .utterance;
                fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
            }
            Lookup::Miss | Lookup::Gone => self.say(t(M::ReviewFocus), fx),
        }
    }

    fn exec_act(&mut self, stage: ActStage, fx: &mut ReaderEffects) -> Step {
        let Some(cur) = self.cursor() else {
            self.say(t(M::ReviewNotActive), fx);
            return Step::Done;
        };
        let row = self.review_pointer_row();
        match row {
            PointerRow::Refused(Refusal::Desktop) => {
                self.say(t(M::ReviewNoLocation), fx);
                Step::Done
            }
            PointerRow::Refused(Refusal::Secret | Refusal::NoLocation) => {
                match stage {
                    ActStage::Activate => self.say(t(M::ReviewCannotActivate), fx),
                    ActStage::Focus | ActStage::Select => {
                        self.review.counters.review_move_focus_unsupported += 1;
                        self.say(t(M::ReviewCannotMoveFocus), fx);
                    }
                }
                Step::Done
            }
            PointerRow::Doc { doc, node, .. } => self.exec_act_doc(&cur, doc, node, stage, fx),
            PointerRow::Native { node, .. } => {
                // A native node joined to a live document is presented through its document
                // node (browser chrome keeps the AT-SPI action; ADR-0035 2.6).
                if self.nav_joined_doc(ReviewNode::Node(node))
                    && let Some((doc, node0)) = self.doc_ref_for(ReviewNode::Node(node))
                {
                    return self.exec_act_doc(&cur, doc, node0, stage, fx);
                }
                if matches!(self.dir.view(node), Lookup::Gone) {
                    self.say(t(M::ReviewObjectGone), fx);
                    return Step::Done;
                }
                // ADR-0035 2.6: activate tries the current node's AT-SPI action, then walks up
                // ancestors (NVDA GC:1862-1903). Skip nodes whose snapshot already says they
                // have no Action interface; an unsupported reply walks further on the parent.
                let target = if stage == ActStage::Activate {
                    let Some(target) = self.action_candidate_from(node) else {
                        self.say(t(M::ReviewCannotActivate), fx);
                        return Step::Done;
                    };
                    target
                } else {
                    node
                };
                self.exec_act_on(target, stage)
            }
        }
    }

    /// The `Suspend` for one AT-SPI action on `node`.
    fn exec_act_on(&mut self, node: NodeKey, stage: ActStage) -> Step {
        let act = match stage {
            ActStage::Focus => ActionReq::Focus { node },
            ActStage::Select => ActionReq::Select { node },
            ActStage::Activate => ActionReq::DoDefault { node },
        };
        let req = NavReqId(self.review.id());
        Step::Suspend {
            what: What::Act(req, stage, node),
            effect: Box::new(ReaderEffect::ReviewAct { req, act }),
            wait: super::INTERACTIVE,
        }
    }

    /// The first live, non-secret node at or above `start` that may have an AT-SPI action: the
    /// node itself when its capability snapshot is unknown or claims Action, otherwise the
    /// nearest ancestor that can, up to the application root (bounded). `None` when no ancestor
    /// can act (no Action interface anywhere up the chain).
    fn action_candidate_from(&self, start: NodeKey) -> Option<NodeKey> {
        let mut cur = start;
        for _ in 0..64 {
            let Lookup::Hit(v) = self.dir.view(cur) else {
                return None;
            };
            if self.node_secret_or_gone_now(cur) {
                return None;
            }
            let caps = v.snap.caps();
            if !caps.is_known() || caps.has_action() {
                return Some(cur);
            }
            if is_app_root(&v.snap) {
                return None;
            }
            let parent = v
                .snap
                .parent()
                .filter(|_| v.snap.have().contains(PropMask::PARENT))?;
            if parent.app != start.app {
                return None;
            }
            cur = parent;
        }
        None
    }

    /// The next ancestor candidate after `node` (same walk as [`Self::action_candidate_from`]).
    fn next_action_ancestor(&self, node: NodeKey) -> Option<NodeKey> {
        let Lookup::Hit(v) = self.dir.view(node) else {
            return None;
        };
        if is_app_root(&v.snap) {
            return None;
        }
        let parent = v
            .snap
            .parent()
            .filter(|_| v.snap.have().contains(PropMask::PARENT))?;
        if parent.app != node.app {
            return None;
        }
        self.action_candidate_from(parent)
    }

    /// Document actions of `review.activate` / `review.move_focus` (`DocAction`, zero AT-SPI
    /// action on the browser chrome). A focusable target that the document refuses falls through
    /// to the ADR-0025 item click when mouse emulation is enabled (ADR-0035 2.6).
    fn exec_act_doc(
        &mut self,
        cur: &ReviewCursor,
        doc: DocId,
        node0: DocNodeId,
        stage: ActStage,
        fx: &mut ReaderEffects,
    ) -> Step {
        let Some(h) = self.web.as_ref().and_then(|b| b.docs.get(doc)) else {
            if cur.nav.is_doc() {
                return self.doc_lost(cur, fx);
            }
            self.say(t(M::ReviewObjectGone), fx);
            return Step::Done;
        };
        match stage {
            ActStage::Focus | ActStage::Select => {
                if h.read.with(|d| crate::vact::is_synthetic(d, node0)) {
                    // A synthetic node has no connector target (ADR-0028 VA-6): never send it
                    // (or its host) as a document focus request.
                    self.review.counters.review_move_focus_unsupported += 1;
                    self.say(t(M::ReviewCannotMoveFocus), fx);
                    return Step::Done;
                }
                if let Some(n) = h.read.with(|d| focus_target(d, node0)) {
                    fx.push(ReaderEffect::Web(WebEffect::Act {
                        doc,
                        node: n,
                        act: DocAction::Focus,
                    }));
                    return Step::Done;
                }
                if self.review_pointer_move_focus(fx) {
                    return Step::Done;
                }
                self.review.counters.review_move_focus_unsupported += 1;
                self.say(t(M::ReviewCannotMoveFocus), fx);
                Step::Done
            }
            ActStage::Activate => {
                let synthetic = h.read.with(|d| {
                    (d.is_attached(node0) && crate::vact::is_synthetic(d, node0))
                        .then(|| crate::vact::vbutton_of(d, node0))
                });
                if let Some(button) = synthetic {
                    if button.is_some() {
                        // A virtual button runs its host's offered action through the core,
                        // never a connector request (ADR-0028 VA-6).
                        if !self.vact_activate_button(
                            doc,
                            node0,
                            crate::vact::ConfirmGesture::ReviewActivate,
                            fx,
                        ) {
                            self.say(t(M::ReviewCannotActivate), fx);
                        }
                    } else {
                        self.say(t(M::ReviewCannotActivate), fx);
                    }
                    return Step::Done;
                }
                if let Some(n) = h.read.with(|d| activate_target(d, node0)) {
                    self.web_record_action_origin(doc, n);
                    self.cmd.doc_click_pending = Some(crate::commands::DocClickPending {
                        doc,
                        node: n,
                        button: Button::Left,
                        row: self.review_pointer_row(),
                        at: self.now,
                    });
                    fx.push(ReaderEffect::Web(WebEffect::Act {
                        doc,
                        node: n,
                        act: DocAction::Activate(Activation::new(ActivateIntent::Primary)),
                    }));
                } else {
                    self.say(t(M::ReviewCannotActivate), fx);
                }
                Step::Done
            }
        }
    }

    /// The ADR-0035 2.6 last step of `review.move_focus`: the ADR-0025 action-first item click
    /// when mouse emulation is enabled and a pointer target exists. `true` when the click was
    /// dispatched (it speaks its own outcome).
    pub(crate) fn review_pointer_move_focus(&mut self, fx: &mut ReaderEffects) -> bool {
        if !self.cmd.effective.mouse.enabled || !self.cmd.pointer.avail().can_call() {
            return false;
        }
        if self.review_pointer_row().locate().is_none() {
            return false;
        }
        self.mouse_item_click(Button::Left, fx);
        true
    }

    /// The document node a hit native node belongs to (joined, a document root, or a native
    /// descendant of either). No IPC.
    fn hit_doc_node(&self, hit: NodeKey) -> Option<(DocId, DocNodeId)> {
        let (docs, join) = self.web_parts()?;
        doc_node_for_hit(
            hit,
            &|k| join.get(k),
            &|k| {
                docs.by_root(k).and_then(|h| {
                    let doc = h.doc;
                    let root = h.read.with(gorca_doc::web::WebDoc::root)?;
                    Some((doc, root))
                })
            },
            &|k| {
                let Lookup::Hit(v) = self.dir.view(k) else {
                    return None;
                };
                v.snap
                    .have()
                    .contains(PropMask::PARENT)
                    .then(|| v.snap.parent())
                    .flatten()
            },
            &|d| docs.get(d).is_some(),
        )
    }

    fn hit_secret_now(&self, node: NodeKey) -> bool {
        match self.dir.view(node) {
            Lookup::Hit(v) => {
                let entry = entry_of(&v.snap);
                v.snap.is_sensitive() || crate::present::node::is_secret(&entry, &v.snap)
            }
            Lookup::Miss => false,
            Lookup::Gone => true,
        }
    }

    /// Enter review (or replace the cursor when already in review) at `cursor`.
    fn enter_pointer_review(&mut self, cursor: ReviewCursor, fx: &mut ReaderEffects) {
        match self.mode {
            Mode::Review { .. } => self.set_cursor(cursor),
            Mode::Browse { doc, sticky } => {
                let origin = self.web_cursor_key().map_or(cursor.nav, ReviewNode::Node);
                self.on_mode(
                    ModeMsg::EnterReview {
                        origin: ReviewOrigin {
                            node: origin,
                            from: ReviewFrom::Browse { doc, sticky },
                        },
                        cursor,
                    },
                    fx,
                );
            }
            Mode::Focus => {
                let origin = self.current_node().map_or(cursor.nav, ReviewNode::Node);
                self.on_mode(
                    ModeMsg::EnterReview {
                        origin: ReviewOrigin {
                            node: origin,
                            from: ReviewFrom::Focus,
                        },
                        cursor,
                    },
                    fx,
                );
            }
            Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => {}
        }
    }

    /// `mouse.review_to_pointer` (ADR-0035 2.9, MO-6): the hit node becomes the navigator. In
    /// Document kind it maps through `WebJoin::get`; in Object kind it is the native node (or
    /// doc node when joined); in Screen kind the point maps to the line/zone of the surface's
    /// model, switching surfaces when the pointer is over another window. Times out or a hit
    /// with no location leaves the cursor unchanged and says "no location".
    pub(crate) fn apply_pointer_hit(
        &mut self,
        hit: crate::commands::PointerHit,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        let kind = match self.mode {
            Mode::Review { cursor, .. } => cursor.kind(),
            Mode::Browse { .. } => ReviewKind::Document,
            Mode::Focus => ReviewKind::Object,
            Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => {
                self.say_error(t(M::MouseNoLocation), fx);
                return;
            }
        };
        self.abandon_pending();
        self.review.step_started = Some(now);
        match kind {
            ReviewKind::Document => {
                let Some((doc, dnode)) = self.hit_doc_node(hit.hit) else {
                    self.say_error(t(M::MouseNoLocation), fx);
                    return;
                };
                if self.doc_secret_now(doc, dnode) {
                    self.say_error(t(M::MouseNoLocation), fx);
                    return;
                }
                let Some(mut model) = self.doc_model_for(doc) else {
                    self.say_error(t(M::MouseNoLocation), fx);
                    return;
                };
                if model.live_revision() != model.seen_rev {
                    model.adopt_revision();
                }
                let off = self
                    .web
                    .as_ref()
                    .and_then(|b| b.docs.get(doc))
                    .and_then(|h| h.read.with(|d| doc_offset_of(d, dnode)))
                    .unwrap_or(0);
                let Some(pos) = model.pos_for_flat(off).or_else(|| model.pos_for_flat(0)) else {
                    self.say_error(t(M::MouseNoLocation), fx);
                    return;
                };
                self.review.doc = Some(model);
                let cursor = ReviewCursor {
                    nav: ReviewNode::Doc { doc, node: dnode },
                    pos: ReviewPos::Document(Some(pos)),
                };
                self.enter_pointer_review(cursor, fx);
                self.exec(RCmd::Flat(FlatMove::CurLine), 1, 0, Queue::new(), now, fx);
            }
            ReviewKind::Object => {
                if self.hit_secret_now(hit.hit) {
                    self.say_error(t(M::MouseNoLocation), fx);
                    return;
                }
                let nav = match self.web_parts() {
                    Some((docs, join)) => {
                        object_node_for_hit(hit.hit, &|k| join.get(k), &|d| docs.get(d).is_some())
                    }
                    None => ReviewNode::Node(hit.hit),
                };
                if let ReviewNode::Doc { doc, node } = nav
                    && self.doc_secret_now(doc, node)
                {
                    self.say_error(t(M::MouseNoLocation), fx);
                    return;
                }
                let cursor = ReviewCursor {
                    nav,
                    pos: ReviewPos::Object {
                        offset: 0,
                        text_line: None,
                    },
                };
                self.enter_pointer_review(cursor, fx);
                self.exec(RCmd::ObjCurrent, 1, 0, Queue::new(), now, fx);
            }
            ReviewKind::Screen => self.apply_pointer_hit_screen(hit, now, fx),
        }
    }

    fn apply_pointer_hit_screen(
        &mut self,
        hit: crate::commands::PointerHit,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        if self.hit_secret_now(hit.hit) {
            self.say_error(t(M::MouseNoLocation), fx);
            return;
        }
        // Screen over a live document mirror (ADR-0035 2.2 source selection): a joined hit
        // uses the document source; otherwise the surface's geometry/terminal model.
        if let Some((doc, dnode)) = self.hit_doc_node(hit.hit) {
            if self.doc_secret_now(doc, dnode) {
                self.say_error(t(M::MouseNoLocation), fx);
                return;
            }
            if let Some(mut model) = self.doc_model_for(doc) {
                if model.live_revision() != model.seen_rev {
                    model.adopt_revision();
                }
                let off = self
                    .web
                    .as_ref()
                    .and_then(|b| b.docs.get(doc))
                    .and_then(|h| h.read.with(|d| doc_offset_of(d, dnode)))
                    .unwrap_or(0);
                if let Some(pos) = model.pos_for_flat(off).or_else(|| model.pos_for_flat(0)) {
                    self.review.doc = Some(model);
                    let cursor = ReviewCursor {
                        nav: ReviewNode::Doc { doc, node: dnode },
                        pos: ReviewPos::Screen(Some(pos)),
                    };
                    self.enter_pointer_review(cursor, fx);
                    self.exec(RCmd::Flat(FlatMove::CurLine), 1, 0, Queue::new(), now, fx);
                    return;
                }
            }
        }
        // A geometry/terminal model of the surface: the line and zone under the point.
        let surface_bounds = [
            Some(hit.surface),
            super::desktop::surface_containing(&self.dir, hit.hit),
            Some(hit.hit),
        ]
        .into_iter()
        .flatten()
        .find_map(|s| match self.dir.view(s) {
            Lookup::Hit(v) => v.snap.bounds(),
            Lookup::Miss | Lookup::Gone => None,
        });
        // A model may only serve the hit surface: its surface is the hit surface or the hit
        // node, or the hit node contributes a zone to it. Never an app-equality fallback across
        // windows of the same application (R7 M1).
        let mut best: Option<(u8, &Arc<LineModel>)> = None;
        for m in [
            self.review.cur.as_ref(),
            self.review.prev.as_ref(),
            self.review.held.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            let rank = if m.surface == hit.surface {
                0
            } else if m.surface == hit.hit {
                1
            } else if m.contains_node(hit.hit) {
                2
            } else {
                continue;
            };
            if best.is_none_or(|(r, _)| rank < r) {
                best = Some((rank, m));
            }
        }
        let model = best.map(|(_, m)| Arc::clone(m));
        if let Some(m) = model
            && let Some(pos) = line_pos_at_point(&m, Some(hit.hit), hit.point, surface_bounds)
        {
            let nav = match pos.anchor.node {
                ZoneTarget::Node(k) => ReviewNode::Node(k),
                ZoneTarget::Doc { doc, node } => ReviewNode::Doc { doc, node },
            };
            let cursor = ReviewCursor {
                nav,
                pos: ReviewPos::Screen(Some(pos)),
            };
            self.enter_pointer_review(cursor, fx);
            let is_cur = self.review.cur.as_ref().is_some_and(|c| c.id == m.id);
            let is_held = self.review.held.as_ref().is_some_and(|h| h.id == m.id);
            if !is_cur && !is_held {
                self.install_model(&m, now, fx);
            }
            self.exec(RCmd::Flat(FlatMove::CurLine), 1, 0, Queue::new(), now, fx);
            return;
        }
        // No model in memory for that surface: start Screen review at the hit node; the flat
        // step builds or re-anchors the surface model (cross-surface switch).
        let cursor = ReviewCursor::at(ReviewNode::Node(hit.hit), ReviewKind::Screen);
        self.enter_pointer_review(cursor, fx);
        self.exec(RCmd::Flat(FlatMove::CurLine), 1, 0, Queue::new(), now, fx);
    }

    fn on_action_done(
        &mut self,
        stage: ActStage,
        node: NodeKey,
        result: Result<(), NavFetchError>,
        p: Pending,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        match (stage, result) {
            // Success is confirmed by an event, not by the reply (ADR-0006 7).
            (_, Ok(())) => {}
            (ActStage::Focus, Err(_)) => {
                // GTK4 refuses GrabFocus (F-4): try selecting the item in its parent.
                let queued = p.queued;
                self.exec_act_stage(ActStage::Select, queued, now, fx);
                return;
            }
            (ActStage::Select, Err(_)) => {
                if !self.review_pointer_move_focus(fx) {
                    self.review.counters.review_move_focus_unsupported += 1;
                    self.say(t(M::ReviewCannotMoveFocus), fx);
                }
            }
            (ActStage::Activate, Err(NavFetchError::Unsupported)) => {
                // No action on this node: walk up to the nearest ancestor that can act, within
                // the same step budget. Only a chain with no action anywhere says cannot activate.
                if let Some(target) = self
                    .next_action_ancestor(node)
                    .filter(|_| !self.budget_spent(now))
                {
                    let step = self.exec_act_on(target, ActStage::Activate);
                    if let Some(rest) =
                        self.settle(step, (p.cmd, p.rep, p.attempts), p.queued, now, fx)
                    {
                        self.finish_queue(rest, now, fx);
                    }
                    return;
                }
                self.say(t(M::ReviewCannotActivate), fx);
            }
            (ActStage::Activate, Err(_)) => self.say(t(M::ReviewCannotActivate), fx),
        }
        self.finish_queue(p.queued, now, fx);
    }

    fn exec_act_stage(
        &mut self,
        stage: ActStage,
        queued: Queue,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        let step = self.exec_act(stage, fx);
        if let Some(rest) = self.settle(step, (RCmd::MoveFocus, 1, 0), queued, now, fx) {
            self.finish_queue(rest, now, fx);
        }
    }

    // ---- status bar (ADR-0006 8) ----------------------------------------------------------

    fn exec_status_bar(&mut self, rep: u8, attempts: u8, fx: &mut ReaderEffects) -> Step {
        let Some(node) = self.current_node() else {
            self.say_error(t(M::NoFocus), fx);
            return Step::Done;
        };
        let surface = match self.surface_of(node) {
            Ok(s) => s,
            Err(op) => {
                if attempts >= self.review.limits.nav_suspensions {
                    self.status_bar_fallback(fx);
                    return Step::Done;
                }
                return self.nav_suspend(op);
            }
        };
        // 1. Mirror search, zero IPC.
        if let Some(bar) = self.find_status_bar_in_mirror(surface) {
            self.speak_status_bar(bar, rep, fx);
            return Step::Done;
        }
        if attempts == 0 {
            // 2. One Collection call.
            let req = NavReqId(self.review.id());
            return Step::Suspend {
                what: What::StatusBar(req),
                effect: Box::new(ReaderEffect::ReviewStatusBar { req, root: surface }),
                wait: super::INTERACTIVE,
            };
        }
        self.status_bar_fallback(fx);
        Step::Done
    }

    fn find_status_bar_in_mirror(&self, surface: NodeKey) -> Option<NodeKey> {
        let mut queue = std::collections::VecDeque::from([surface]);
        let mut seen = 0usize;
        while let Some(k) = queue.pop_front() {
            seen += 1;
            if seen > 2_048 {
                return None;
            }
            let Lookup::Hit(v) = self.dir.view(k) else {
                continue;
            };
            if entry_of(&v.snap).sem.role == SemRole::Status
                && v.snap.struct_state().contains(StructFlags::SHOWING)
            {
                return Some(k);
            }
            if let gorca_model::ChildList::Known(kids) = &v.snap.children() {
                queue.extend(kids.iter().copied());
            }
        }
        None
    }

    fn speak_status_bar(&mut self, bar: NodeKey, rep: u8, fx: &mut ReaderEffects) {
        let mut parts: Vec<String> = Vec::new();
        if let Lookup::Hit(v) = self.dir.view(bar) {
            if let Some(n) = crate::present::entry_of(&v.snap)
                .name
                .as_deref()
                .filter(|n| !n.is_empty())
            {
                parts.push(n.to_owned());
            }
            let mut stack: Vec<NodeKey> = match &v.snap.children() {
                gorca_model::ChildList::Known(k) => k.iter().rev().copied().collect(),
                gorca_model::ChildList::Count(_) | gorca_model::ChildList::Unknown => Vec::new(),
            };
            let mut seen = 0;
            while let Some(k) = stack.pop() {
                seen += 1;
                if seen > 64 {
                    break;
                }
                let Lookup::Hit(c) = self.dir.view(k) else {
                    continue;
                };
                if !c.snap.struct_state().contains(StructFlags::SHOWING) {
                    continue;
                }
                let t = zone::flat_text(&c.snap);
                let leaf = !matches!(&c.snap.children(), gorca_model::ChildList::Known(k) if !k.is_empty());
                if leaf && !t.is_empty() {
                    parts.push(t);
                }
                if let gorca_model::ChildList::Known(kids) = &c.snap.children() {
                    stack.extend(kids.iter().rev().copied());
                }
            }
        }
        let text = if parts.is_empty() {
            t(M::ReviewStatusBar).to_owned()
        } else {
            parts.join(", ")
        };
        let text = if rep >= 2 {
            self.review_spell(&text)
        } else {
            text
        };
        self.say(&text, fx);
    }

    /// 3. The bottom line of the surface's model, else 4. nothing found.
    fn status_bar_fallback(&mut self, fx: &mut ReaderEffects) {
        let last = self
            .review
            .cur
            .as_ref()
            .filter(|m| {
                self.current_node()
                    .is_some_and(|n| m.app == n.app && !m.lines.is_empty())
            })
            .map(|m| {
                line_text(
                    m,
                    u32::try_from(m.lines.len().saturating_sub(1)).unwrap_or(0),
                )
            });
        match last {
            Some(t) => self.say(&t, fx),
            None => self.say(t(M::ReviewNoStatusBar), fx),
        }
    }

    /// Find over Document review (ADR-0035 2.2, 2.3): the live document, its revision and the
    /// cursor's document flat offset when the review cursor is in a document line view.
    pub(crate) fn review_doc_find_surface(
        &mut self,
    ) -> Option<(DocId, gorca_doc::web::DocRead, u64, u32)> {
        let cur = self.cursor()?;
        if cur.kind() != ReviewKind::Document && !cur.nav.is_doc() {
            return None;
        }
        let (doc, _) = self.doc_ref_for(cur.nav)?;
        let model = self.doc_model_for(doc)?;
        let read = self.web.as_ref()?.docs.get(doc)?.read.clone();
        let rev = read.with(gorca_doc::web::WebDoc::revision);
        let off = match cur.pos {
            ReviewPos::Document(Some(p)) | ReviewPos::Screen(Some(p)) => model.flat_origin(&p),
            ReviewPos::Object { .. } | ReviewPos::Screen(_) | ReviewPos::Document(_) => 0,
        };
        Some((doc, read, rev, off))
    }

    /// The current Document review surface for validating a pending find answer.
    pub(crate) fn review_doc_cursor_flat(&self) -> Option<(DocId, u64, u32)> {
        let cur = self.cursor()?;
        let (doc, _) = self.doc_ref_for(cur.nav)?;
        let model = self.review.doc.as_ref().filter(|m| m.doc == doc)?;
        let rev = model.live_revision();
        let off = match cur.pos {
            ReviewPos::Document(Some(p)) | ReviewPos::Screen(Some(p)) => model.flat_origin(&p),
            ReviewPos::Object { .. } | ReviewPos::Screen(_) | ReviewPos::Document(_) => 0,
        };
        Some((doc, rev, off))
    }

    /// The lazy document model for find to map a match offset back to a review line.
    pub(crate) fn review_doc_model(&mut self, doc: DocId) -> Option<DocModel> {
        self.doc_model_for(doc)
    }

    /// Document notices that concern review (ADR-0035 2.3, 2.6): a closed document falls back
    /// to Object review at the live surface root, and failed doc actions say why.
    pub(crate) fn review_on_doc(
        &mut self,
        n: &crate::doc_actor::DocNotice,
        fx: &mut ReaderEffects,
    ) {
        match n {
            crate::doc_actor::DocNotice::Gone { doc } => {
                let surface = self
                    .review
                    .doc
                    .as_ref()
                    .filter(|m| m.doc == *doc)
                    .map(|m| m.surface);
                if self.review.doc.as_ref().is_some_and(|m| m.doc == *doc) {
                    self.review.doc = None;
                }
                let Some(cur) = self.cursor() else { return };
                let hit = matches!(cur.nav, ReviewNode::Doc { doc: d, .. } if d == *doc);
                if !hit {
                    return;
                }
                let origin = match self.mode {
                    Mode::Review { origin, .. } => origin.node.node(),
                    Mode::Focus
                    | Mode::Browse { .. }
                    | Mode::PassThrough { .. }
                    | Mode::InputHelp { .. }
                    | Mode::Chooser { .. }
                    | Mode::Prompt { .. }
                    | Mode::Map { .. } => None,
                };
                let key = surface.or(origin).or_else(|| self.current_node());
                if let Some(k) = key.filter(|k| !matches!(self.dir.view(*k), Lookup::Gone)) {
                    self.set_cursor(ReviewCursor::at(k, ReviewKind::Object));
                    let _ = self.speak_object(k, 1, 0, fx);
                } else {
                    self.review.counters.review_surface_gone += 1;
                    self.abandon_pending();
                    self.on_mode(ModeMsg::ExitReview, fx);
                }
            }
            crate::doc_actor::DocNotice::FocusFailed { doc } => {
                if matches!(self.mode, Mode::Review { cursor, .. }
                    if matches!(cursor.nav, ReviewNode::Doc { doc: d, .. } if d == *doc))
                {
                    self.say(t(M::ReviewCannotMoveFocus), fx);
                }
            }
            crate::doc_actor::DocNotice::ActionFailed { doc, gone, .. } => {
                if matches!(self.mode, Mode::Review { cursor, .. }
                    if matches!(cursor.nav, ReviewNode::Doc { doc: d, .. } if d == *doc))
                {
                    self.say(
                        t(if *gone {
                            M::WebItemGone
                        } else {
                            M::ReviewCannotActivate
                        }),
                        fx,
                    );
                }
            }
            crate::doc_actor::DocNotice::ActionNoAction { doc, node } => {
                if self.doc_click_fallback(*doc, *node, fx) {
                    return;
                }
                if matches!(self.mode, Mode::Review { cursor, .. }
                    if matches!(cursor.nav, ReviewNode::Doc { doc: d, node: n } if d == *doc && n == *node))
                {
                    self.say(t(M::ReviewCannotActivate), fx);
                }
            }
            crate::doc_actor::DocNotice::ActivateFailed { doc, node, reason } => {
                if matches!(self.mode, Mode::Review { cursor, .. }
                    if matches!(cursor.nav, ReviewNode::Doc { doc: d, node: n } if d == *doc && n == *node))
                {
                    self.say(
                        t(match reason {
                            gorca_doc_source_api::ActivationFailure::Changed
                            | gorca_doc_source_api::ActivationFailure::Secret => M::WebItemGone,
                            gorca_doc_source_api::ActivationFailure::NoMechanism
                            | gorca_doc_source_api::ActivationFailure::Covered
                            | gorca_doc_source_api::ActivationFailure::Unverified
                            | gorca_doc_source_api::ActivationFailure::Busy
                            | gorca_doc_source_api::ActivationFailure::Timeout
                            | gorca_doc_source_api::ActivationFailure::Unavailable => {
                                M::ReviewCannotActivate
                            }
                        }),
                        fx,
                    );
                }
            }
            crate::doc_actor::DocNotice::Activated { .. }
            | crate::doc_actor::DocNotice::FirstUseful { .. }
            | crate::doc_actor::DocNotice::Site { .. }
            | crate::doc_actor::DocNotice::PrivateWindow { .. }
            | crate::doc_actor::DocNotice::SecretMarked { .. }
            | crate::doc_actor::DocNotice::Changed { .. }
            | crate::doc_actor::DocNotice::Policy { .. }
            | crate::doc_actor::DocNotice::NoDocument { .. }
            | crate::doc_actor::DocNotice::InDocument { .. }
            | crate::doc_actor::DocNotice::WebApp { .. }
            | crate::doc_actor::DocNotice::WebAppOff { .. }
            | crate::doc_actor::DocNotice::Loaded { .. }
            | crate::doc_actor::DocNotice::ActionDone { .. }
            | crate::doc_actor::DocNotice::ActionDisplaced { .. }
            | crate::doc_actor::DocNotice::Live { .. }
            | crate::doc_actor::DocNotice::Label { .. }
            | crate::doc_actor::DocNotice::Probed { .. }
            | crate::doc_actor::DocNotice::SelectionDone { .. } => {}
        }
    }

    /// The review line model a find runs over: the current model when it serves the navigator,
    /// or a fresh build started through the existing review build task (ADR-0034 §2.5).
    pub(crate) fn find_pick_review_model(
        &mut self,
        fx: &mut ReaderEffects,
    ) -> crate::find::flow::FindModelPick {
        use crate::find::flow::FindModelPick;
        let nav = match self.mode {
            Mode::Review { cursor, .. } => match cursor.nav.node() {
                Some(n) => n,
                None => return FindModelPick::Silent,
            },
            Mode::Focus => match self.current_node() {
                Some(n) => n,
                None => return FindModelPick::Silent,
            },
            Mode::Browse { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => return FindModelPick::Silent,
        };
        if let Some(m) = self.review.cur.as_ref().and_then(|m| {
            (m.app == nav.app && (m.surface == nav || m.contains_node(nav))).then(|| Arc::clone(m))
        }) {
            if m.source != LineSource::Terminal
                || self
                    .term_snapshot(nav)
                    .is_some_and(|s| s.generation == m.built_rev)
            {
                return FindModelPick::Ready(m);
            }
            // A terminal whose screen generation moved on: rebuild from the tracked screen.
            let now = self.now;
            if let Some(fresh) = self.term_review_model(nav, now, fx) {
                return FindModelPick::Ready(fresh);
            }
            return FindModelPick::Silent;
        }
        // A tracked terminal's screen model is built from the held screen with no IPC.
        if self.term_snapshot(nav).is_some() {
            let now = self.now;
            if let Some(m) = self.term_review_model(nav, now, fx) {
                return FindModelPick::Ready(m);
            }
        }
        // An untracked terminal needs its screen read tied to a review step; find stays silent
        // until a screen model exists. With terminal tracking off (X-7) its content is not in the
        // search surface at all, so never fall through to a geometry model over the app tree.
        if self.term_untracked_focus(nav).is_some()
            || matches!(self.dir.view(nav), Lookup::Hit(v) if entry_of(&v.snap).sem.role == SemRole::Terminal)
        {
            return FindModelPick::Silent;
        }
        match self.pick_model(nav) {
            Pick::Ready(m, _) => FindModelPick::Ready(m),
            Pick::Build(surface) => {
                let build = self.find_build_review_model(surface, fx);
                FindModelPick::Building(build)
            }
            Pick::Ancestry(_) | Pick::Gone => FindModelPick::Silent,
        }
    }

    /// Start a review model build for find without a review command pending.
    fn find_build_review_model(&mut self, surface: NodeKey, fx: &mut ReaderEffects) -> BuildId {
        let build = BuildId(self.review.id());
        self.review.counters.review_builds += 1;
        fx.push(ReaderEffect::ReviewBuild(BuildRequest {
            build,
            surface,
            prev: None,
            dirty: None,
            interactive: true,
        }));
        build
    }
}

fn zone_global(m: &LineModel, p: &FlatPos) -> usize {
    m.lines
        .get(p.line as usize)
        .map_or(0, |l| l.zones.start as usize + usize::from(p.zone))
}

/// Newlines carried by an edit delta, when its text is available.
fn delta_newlines(delta: &TextDelta) -> u32 {
    let text = match delta {
        TextDelta::Insert { text, .. }
        | TextDelta::Delete { text, .. }
        | TextDelta::Replaced { text } => text.as_ref(),
    };
    crate::text::decode(text).map_or(0, |s| {
        u32::try_from(s.chars().filter(|c| *c == '\n').count()).unwrap_or(u32::MAX)
    })
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::wildcard_enum_match_arm
    )]

    use std::sync::Arc;
    use std::time::Instant;

    use gorca_doc::web::{DocOp, DocWriter, NodeFlags, NodeSpec, SubtreeSpec, channel};
    use gorca_input_api::{KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind};
    use gorca_mirror::{ApplyOrigin, mirror};
    use gorca_model::sem::SemRole;
    use gorca_model::{
        AppId, ConnectorId, DocId, DocNodeId, Freshness, LocalId, NodeKey, NodeSnapshot, PropMask,
        Role, SnapshotBatch, StateSet,
    };
    use gorca_rt::{EpochCell, mpsc};

    use super::*;
    use crate::browse::{Scope, WebMode};
    use crate::directory::MirrorDirectory;
    use crate::doc_actor::{DocDirectory, DocHandle, DocNotice, WebJoin};
    use crate::mode::{ModeKeys, WebCursor};

    fn app() -> AppId {
        AppId {
            connector: ConnectorId(1),
            serial: 1,
        }
    }

    fn nk(n: u64) -> NodeKey {
        NodeKey {
            app: app(),
            local: LocalId(n),
        }
    }

    fn snap(n: u64, role: Role, name: &str) -> Arc<NodeSnapshot> {
        Arc::new(
            NodeSnapshot::new(nk(n), Freshness::Fresh { at: Instant::now() })
                .with_name(Some(Arc::from(name)))
                .with_have(PropMask::PRESENT)
                .with_test_source(
                    role,
                    StateSet::SHOWING | StateSet::VISIBLE | StateSet::FOCUSABLE,
                ),
        )
    }

    struct DocFx {
        reader: Reader,
        epoch: Arc<EpochCell>,
        docs: Arc<DocDirectory>,
        #[allow(dead_code)]
        join: Arc<WebJoin>,
        writer: DocWriter,
        root: DocNodeId,
        body_text: DocNodeId,
        link: DocNodeId,
        link_text: DocNodeId,
        now: Instant,
    }

    fn spec() -> SubtreeSpec {
        let link = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Link).name("Docs"),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Docs"),
            )],
        );
        let heading = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Heading)
                .level(1)
                .flags(NodeFlags::BREAK_AFTER)
                .name("Welcome"),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Welcome"),
            )],
        );
        let body = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Paragraph).flags(NodeFlags::BREAK_AFTER),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Body text"),
            )],
        );
        SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb).name("Test page"),
            vec![body, heading, link],
        )
    }

    fn fixture() -> DocFx {
        let epoch = Arc::new(EpochCell::new());
        let dir = Arc::new(MirrorDirectory::new());
        let (mut mw, handle) = mirror();
        dir.insert(app(), &handle);
        mw.apply(
            SnapshotBatch {
                nodes: vec![
                    snap(1000, Role::Window, "Browser"),
                    snap(1001, Role::DocumentWeb, "Test page"),
                    snap(1006, Role::Link, "Docs"),
                ],
                ..Default::default()
            },
            ApplyOrigin::Push,
        );
        let (mut writer, read) = channel(11);
        writer
            .apply(DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(crate::doc_actor::legacy_sem_tests::fuse_spec(spec())),
            })
            .unwrap();
        writer.publish();
        let (root, body_text, link, link_text) = read.with(|d| {
            let root = d.root().unwrap();
            let mut ids = d.preorder().filter(|id| *id != root);
            let body_text = ids
                .find(|id| {
                    d.node(*id).is_some_and(|v| {
                        v.role == SemRole::StaticText && v.text == Some("Body text")
                    })
                })
                .unwrap();
            let link = d
                .preorder()
                .find(|id| d.node(*id).is_some_and(|v| v.role == SemRole::Link))
                .unwrap();
            let link_text = d.children(link).next().unwrap();
            (root, body_text, link, link_text)
        });
        let docs = Arc::new(DocDirectory::new());
        let join = Arc::new(WebJoin::new());
        join.set(nk(1001), (DocId(1), root));
        join.set(nk(1006), (DocId(1), link));
        let (ctl, _ctl_rx) = mpsc::channel(4);
        let (ev, _ev_rx) = mpsc::channel(4);
        docs.insert(DocHandle {
            doc: DocId(1),
            app: app(),
            root: nk(1001),
            engine: gorca_model::WebEngine::None,
            read,
            ctl,
            events: ev,
            orphans: Arc::default(),
            repair_flag: Arc::default(),
            timeline: Arc::default(),
        });
        let mut reader = Reader::new(Arc::clone(&epoch), dir, ModeKeys::default())
            .with_web(Arc::clone(&docs), Arc::clone(&join));
        reader.mode = Mode::Browse {
            doc: DocId(1),
            sticky: false,
        };
        if let Some(b) = reader.web.as_mut() {
            b.mode = WebMode::Browse {
                doc: DocId(1),
                cur: WebCursor {
                    node: root,
                    local: 0,
                },
                scope: Scope::Document,
                sticky: false,
            };
            b.active = Some(DocId(1));
        }
        DocFx {
            reader,
            epoch,
            docs,
            join,
            writer,
            root,
            body_text,
            link,
            link_text,
            now: Instant::now(),
        }
    }

    impl DocFx {
        fn cmd(&mut self, c: CoreCmd) -> ReaderEffects {
            let mut fx = ReaderEffects::new();
            self.reader.review_command(c, 1, self.now, &mut fx);
            fx
        }

        fn cursor(&self) -> ReviewCursor {
            match self.reader.mode {
                Mode::Review { cursor, .. } => cursor,
                other => panic!("not in review: {other:?}"),
            }
        }

        fn set_review(&mut self, nav: ReviewNode, pos: ReviewPos) {
            self.reader.mode = Mode::Review {
                origin: ReviewOrigin {
                    node: ReviewNode::Doc {
                        doc: DocId(1),
                        node: self.root,
                    },
                    from: ReviewFrom::Focus,
                },
                cursor: ReviewCursor { nav, pos },
            };
        }
    }

    fn said(fx: &ReaderEffects) -> Vec<String> {
        fx.iter()
            .filter_map(|e| match e {
                ReaderEffect::Speak(s) => Some(
                    s.utterance
                        .segments
                        .iter()
                        .map(|g| &*g.text)
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
                _ => None,
            })
            .collect()
    }

    fn has_ipc(fx: &ReaderEffects) -> bool {
        fx.iter().any(|e| {
            matches!(
                e,
                ReaderEffect::ReviewBuild(_)
                    | ReaderEffect::ReviewNav { .. }
                    | ReaderEffect::ReviewAct { .. }
                    | ReaderEffect::ReviewStatusBar { .. }
                    | ReaderEffect::TextFetch { .. }
            )
        })
    }

    fn web_acts(fx: &ReaderEffects) -> Vec<(DocNodeId, DocAction)> {
        fx.iter()
            .filter_map(|e| match e {
                ReaderEffect::Web(WebEffect::Act { node, act, .. }) => Some((*node, act.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn entering_from_browse_starts_in_document_and_cycles_through_three_kinds_without_ipc() {
        let mut f = fixture();
        let fx = f.cmd(CoreCmd::ReviewCurLine);
        let cur = f.cursor();
        assert_eq!(cur.kind(), ReviewKind::Document);
        assert!(matches!(cur.nav, ReviewNode::Doc { doc: DocId(1), .. }));
        let sp = said(&fx);
        assert!(!sp.is_empty(), "a document line is spoken: {sp:?}");
        assert!(!has_ipc(&fx), "no model build or fetch: {fx:?}");
        assert!(
            sp.iter()
                .any(|s| s.contains("Body text") || s.contains("Welcome")),
            "{sp:?}"
        );

        // Document -> Screen (same document source, still zero IPC).
        let fx = f.cmd(CoreCmd::ReviewModeNext);
        assert_eq!(f.cursor().kind(), ReviewKind::Screen);
        assert!(!has_ipc(&fx));
        assert!(!said(&fx).is_empty());

        // Screen -> Object: the doc node is spoken as a document object.
        let fx = f.cmd(CoreCmd::ReviewModeNext);
        assert_eq!(f.cursor().kind(), ReviewKind::Object);
        assert!(matches!(
            f.cursor().nav,
            ReviewNode::Doc { doc: DocId(1), .. }
        ));
        assert!(!said(&fx).is_empty(), "object review speaks the doc node");
        assert!(!has_ipc(&fx));

        // Object -> Document.
        let fx = f.cmd(CoreCmd::ReviewModeNext);
        assert_eq!(f.cursor().kind(), ReviewKind::Document);
        assert!(!said(&fx).is_empty());
        assert!(!has_ipc(&fx));
    }

    #[test]
    fn document_object_navigation_speaks_doc_nodes_and_crosses_the_join_both_ways() {
        let mut f = fixture();
        let root = f.root;
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: root,
            },
            ReviewPos::Document(None),
        );
        let fx = f.cmd(CoreCmd::ObjectFirstChild);
        let body_text = f.body_text;
        assert_eq!(
            f.cursor().nav,
            ReviewNode::Doc {
                doc: DocId(1),
                node: body_text
            }
        );
        let sp = said(&fx);
        assert!(sp.iter().any(|s| s.contains("Body text")), "{sp:?}");
        assert!(!has_ipc(&fx));

        // Parent crosses the layout paragraph to the doc root.
        let fx = f.cmd(CoreCmd::ObjectParent);
        assert_eq!(
            f.cursor().nav,
            ReviewNode::Doc {
                doc: DocId(1),
                node: root
            }
        );
        assert!(!said(&fx).is_empty());
        assert!(!has_ipc(&fx));

        // Parent of the doc root is the native document node.
        let fx = f.cmd(CoreCmd::ObjectParent);
        assert_eq!(f.cursor().nav, ReviewNode::Node(nk(1001)));
        assert!(!has_ipc(&fx));
        assert!(
            !said(&fx).is_empty(),
            "native root object is spoken: {fx:?}"
        );

        // First child of the native document node is the doc root again.
        let fx = f.cmd(CoreCmd::ObjectFirstChild);
        assert_eq!(
            f.cursor().nav,
            ReviewNode::Doc {
                doc: DocId(1),
                node: root
            }
        );
        assert!(!has_ipc(&fx));
    }

    #[test]
    fn activate_and_move_focus_on_doc_nodes_dispatch_doc_actions() {
        let mut f = fixture();
        let link = f.link;
        let link_text = f.link_text;
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: link_text,
            },
            ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
        );
        let fx = f.cmd(CoreCmd::ReviewActivate);
        assert_eq!(
            web_acts(&fx),
            vec![(
                link,
                DocAction::Activate(Activation::new(ActivateIntent::Primary))
            )]
        );
        assert!(
            !fx.iter()
                .any(|e| matches!(e, ReaderEffect::ReviewAct { .. })),
            "no AT-SPI action for a doc node: {fx:?}"
        );

        let fx = f.cmd(CoreCmd::ReviewMoveFocus);
        assert_eq!(web_acts(&fx), vec![(link, DocAction::Focus)]);
        assert!(
            !fx.iter()
                .any(|e| matches!(e, ReaderEffect::ReviewAct { .. })),
            "no AT-SPI action for a doc node: {fx:?}"
        );
    }

    #[test]
    fn a_revision_change_reanchors_the_review_line_and_a_gone_doc_falls_back_to_object() {
        let mut f = fixture();
        if let Some(b) = f.reader.web.as_mut() {
            b.mode = WebMode::Browse {
                doc: DocId(1),
                cur: WebCursor {
                    node: f.body_text,
                    local: 0,
                },
                scope: Scope::Document,
                sticky: false,
            };
        }
        let fx = f.cmd(CoreCmd::ReviewCurLine);
        let sp = said(&fx);
        assert!(sp.iter().any(|s| s.contains("Body text")), "{sp:?}");
        let before = f.cursor();
        let ReviewPos::Document(Some(oldp)) = before.pos else {
            panic!("document position: {:?}", before.pos);
        };

        // Insert a paragraph before the body: the anchored line shifts down.
        let root = f.root;
        let body_text = f.body_text;
        let body_parent = f
            .docs
            .get(DocId(1))
            .unwrap()
            .read
            .with(|d| d.parent(body_text).unwrap());
        let insert = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Paragraph).flags(NodeFlags::BREAK_AFTER),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Inserted first line"),
            )],
        );
        f.writer
            .apply(DocOp::InsertSubtree {
                parent: Some(root),
                before: Some(body_parent),
                subtree: Arc::new(crate::doc_actor::legacy_sem_tests::fuse_spec(insert)),
            })
            .unwrap();
        f.writer.publish();
        let fx = f.cmd(CoreCmd::ReviewCurLine);
        let sp = said(&fx);
        assert!(
            sp.iter().any(|s| s.contains("Body text")),
            "re-anchored to the same node after the revision change: {sp:?}"
        );
        assert!(
            !sp.iter().any(|s| s.contains("Inserted")),
            "the anchored node wins over line number: {sp:?}"
        );
        let after = f.cursor();
        let ReviewPos::Document(Some(newp)) = after.pos else {
            panic!("document position: {:?}", after.pos);
        };
        assert!(
            newp.line > oldp.line,
            "the line moved down: {} -> {}",
            oldp.line,
            newp.line
        );

        // Document gone: fallback to Object review at the live native surface root.
        f.docs.remove(DocId(1));
        let mut fx2 = ReaderEffects::new();
        f.reader
            .review_on_doc(&DocNotice::Gone { doc: DocId(1) }, &mut fx2);
        let cur = f.cursor();
        assert_eq!(cur.kind(), ReviewKind::Object);
        assert_eq!(cur.nav, ReviewNode::Node(nk(1001)));
    }

    #[test]
    fn s14_document_mark_reanchors_by_line_hash_after_an_edit() {
        let mut f = fixture();
        let body = f.body_text;
        if let Some(b) = f.reader.web.as_mut() {
            b.mode = WebMode::Browse {
                doc: DocId(1),
                cur: WebCursor {
                    node: body,
                    local: 0,
                },
                scope: Scope::Document,
                sticky: false,
            };
        }
        let fx = f.cmd(CoreCmd::ReviewCurLine);
        assert!(said(&fx).iter().any(|s| s.contains("Body text")));
        let ReviewPos::Document(Some(oldp)) = f.cursor().pos else {
            panic!("document position before the edit");
        };
        // Mark column 5 of the body line so the hash re-anchor must keep the column (S5).
        let model = f.reader.doc_model_for(DocId(1)).expect("doc model");
        let marked = model
            .pos_at(oldp.line, oldp.zone, 5)
            .expect("body column 5");
        let nav = f.cursor().nav;
        f.set_review(nav, ReviewPos::Document(Some(marked)));
        let _ = f.cmd(CoreCmd::ReviewCopyMark);
        let mark = f.reader.review.mark.expect("document mark");
        assert_eq!(mark.column, 5);

        // Insert a paragraph before the body: the same scalar offset now points at another line,
        // so `to_mark` must re-anchor by the saved line hash.
        let root = f.root;
        let body_parent = f
            .docs
            .get(DocId(1))
            .unwrap()
            .read
            .with(|d| d.parent(body).unwrap());
        let insert = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Paragraph).flags(NodeFlags::BREAK_AFTER),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Inserted first line"),
            )],
        );
        f.writer
            .apply(DocOp::InsertSubtree {
                parent: Some(root),
                before: Some(body_parent),
                subtree: Arc::new(crate::doc_actor::legacy_sem_tests::fuse_spec(insert)),
            })
            .unwrap();
        f.writer.publish();

        let _ = f.cmd(CoreCmd::ReviewToMark);
        let ReviewPos::Document(Some(newp)) = f.cursor().pos else {
            panic!("document position after to_mark");
        };
        assert!(
            newp.line > oldp.line,
            "the mark follows its line hash: {} -> {}",
            oldp.line,
            newp.line
        );
        assert_eq!(newp.offset, 5, "the hash re-anchor keeps the marked column");
        let fx = f.cmd(CoreCmd::ReviewCurLine);
        assert!(
            said(&fx).iter().any(|s| s.contains("Body text")),
            "to_mark landed on the marked line: {:?}",
            said(&fx)
        );
        assert_eq!(f.reader.review.mark, Some(mark));
    }

    #[test]
    fn find_in_document_review_searches_the_lazy_document_and_lands_on_its_line() {
        let mut f = fixture();
        // Start review in Document at the body paragraph through the RV-3a entry.
        if let Some(b) = f.reader.web.as_mut() {
            b.mode = WebMode::Browse {
                doc: DocId(1),
                cur: WebCursor {
                    node: f.body_text,
                    local: 0,
                },
                scope: Scope::Document,
                sticky: false,
            };
        }
        let _ = f.cmd(CoreCmd::ReviewCurLine);
        assert_eq!(f.cursor().kind(), ReviewKind::Document);
        let mut fx = ReaderEffects::new();
        f.reader.find_submit("Body".to_owned(), &mut fx);
        let sp = said(&fx);
        assert!(
            sp.iter().any(|s| s.contains("Body text")),
            "find lands on the matching document line: {sp:?}"
        );
        let cur = f.cursor();
        assert_eq!(cur.kind(), ReviewKind::Document);
        assert!(matches!(cur.nav, ReviewNode::Doc { doc: DocId(1), .. }));

        // A query that is not in the document says so and does not move the cursor.
        let before = cur;
        let mut fx = ReaderEffects::new();
        f.reader
            .find_submit("not-there-anywhere".to_owned(), &mut fx);
        let sp = said(&fx);
        assert!(
            sp.iter().any(|s| s.to_lowercase().contains("no matches")),
            "{sp:?}"
        );
        assert_eq!(f.cursor(), before);
    }

    #[test]
    fn rv3a_focus_change_forces_object_and_a_caret_move_switches_to_document() {
        let mut f = fixture();
        let root = f.root;
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: root,
            },
            ReviewPos::Document(None),
        );
        // Focus follows review: a focus move leaves review and forces Object for next entry.
        f.reader.last_focus = Some((nk(1006), f.now));
        let mut fx = ReaderEffects::new();
        f.reader.review_focus_changed(&mut fx);
        assert!(f.reader.review.force_object);
        assert!(!matches!(f.reader.mode, Mode::Review { .. }));

        // With focus follows off, a caret move inside the document switches review to Document.
        let mut f = fixture();
        let root = f.root;
        let link = f.link;
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: root,
            },
            ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
        );
        Arc::make_mut(&mut f.reader.cmd.effective)
            .review
            .focus_follows = false;
        f.reader.last_focus = Some((nk(1006), f.now));
        let mut fx = ReaderEffects::new();
        f.reader.review_focus_changed(&mut fx);
        let cur = f.cursor();
        assert_eq!(cur.kind(), ReviewKind::Document);
        assert_eq!(
            cur.nav,
            ReviewNode::Doc {
                doc: DocId(1),
                node: link
            }
        );
    }

    #[test]
    fn r4_4_chrome_focus_keeps_the_review_cursor_and_a_doc_root_switches() {
        let mut f = fixture();
        let root = f.root;
        let before = ReviewCursor {
            nav: ReviewNode::Doc {
                doc: DocId(1),
                node: root,
            },
            pos: ReviewPos::Object {
                offset: 5,
                text_line: None,
            },
        };
        f.reader.mode = Mode::Review {
            origin: ReviewOrigin {
                node: before.nav,
                from: ReviewFrom::Focus,
            },
            cursor: before,
        };
        Arc::make_mut(&mut f.reader.cmd.effective)
            .review
            .focus_follows = false;
        // Browser chrome outside the document mirror: the cursor stays where it was.
        f.reader.last_focus = Some((nk(1000), f.now));
        let mut fx = ReaderEffects::new();
        f.reader.review_focus_changed(&mut fx);
        assert_eq!(f.cursor(), before);
        // The native document root switches to Document at the doc root.
        f.reader.last_focus = Some((nk(1001), f.now));
        let mut fx = ReaderEffects::new();
        f.reader.review_focus_changed(&mut fx);
        let cur = f.cursor();
        assert_eq!(cur.kind(), ReviewKind::Document);
        assert_eq!(
            cur.nav,
            ReviewNode::Doc {
                doc: DocId(1),
                node: root
            }
        );
    }

    fn doc_chunks(fx: &ReaderEffects) -> Vec<String> {
        fx.iter()
            .filter_map(|e| {
                if let ReaderEffect::SayAllChunk { intent, .. } = e {
                    Some(
                        intent
                            .utterance
                            .segments
                            .iter()
                            .map(|g| &*g.text)
                            .collect::<Vec<_>>()
                            .join(" "),
                    )
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn s14_document_selection_and_read_window_say_all() {
        let mut f = fixture();
        let root = f.root;
        let body = f.body_text;
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: root,
            },
            ReviewPos::Document(None),
        );
        let model = f.reader.doc_model_for(DocId(1)).expect("doc model");
        let off = model
            .with_doc(|d| super::doc_offset_of(d, body))
            .unwrap_or(0);
        let total = model.with_doc(gorca_doc::web::WebDoc::text_len);
        assert!(total > off + 4, "body text has offsets");
        if let Some(b) = f.reader.web.as_mut() {
            b.sel = Some((off, off + 4));
        }
        let fx = f.cmd(CoreCmd::ReviewStartOfSelection);
        let start = f.cursor();
        assert_eq!(start.kind(), ReviewKind::Document);
        assert!(matches!(start.pos, ReviewPos::Document(Some(p)) if model.flat_origin(&p) == off));
        assert!(
            said(&fx).iter().any(|s| s.contains("Body")),
            "{:?}",
            said(&fx)
        );
        let fx = f.cmd(CoreCmd::ReviewEndOfSelection);
        let end = f.cursor();
        assert!(
            matches!(end.pos, ReviewPos::Document(Some(p)) if model.flat_origin(&p) == off + 3)
        );
        assert!(!said(&fx).is_empty());
        if let Some(b) = f.reader.web.as_mut() {
            b.sel = None;
        }
        let before = f.cursor();
        let fx = f.cmd(CoreCmd::ReviewStartOfSelection);
        assert_eq!(said(&fx), ["no selection"]);
        assert_eq!(f.cursor(), before);

        // read_window and say_all over Document lines, aborted by a key.
        let fx = f.cmd(CoreCmd::InfoReadWindow);
        let chunks = doc_chunks(&fx);
        assert!(!chunks.is_empty(), "{:?}", said(&fx));
        let fx = f.cmd(CoreCmd::ReviewSayAll);
        assert!(!doc_chunks(&fx).is_empty());
        assert!(f.reader.review.line_say_all.is_some());
        let e = f.epoch.advance();
        let _ = f.reader.handle(
            crate::reader::ReaderMsg::Key(KeyIntent {
                event: KeyEvent {
                    keycode: 0,
                    keysym: 0xff95,
                    unichar: 0,
                    modifiers: Modifiers::empty(),
                    pressed: true,
                },
                kind: PressKind::Press,
                class: KeyClass::Command(CoreCmd::ReviewCurLine.id()),
                repeat: 1,
                chord: None,
                epoch: e,
                at: f.now,
            }),
            f.now,
        );
        assert!(f.reader.review.line_say_all.is_none());
        let fx = f.cmd(CoreCmd::ReviewSayAll);
        assert!(f.reader.review.line_say_all.is_some());
        assert!(!doc_chunks(&fx).is_empty());
        let stopped = f.reader.handle(
            crate::reader::ReaderMsg::Text(crate::text::TextMsg::Progress(
                gorca_speech::LaneProgress::Stopped(gorca_model::UttId(1)),
            )),
            f.now,
        );
        assert!(doc_chunks(&stopped).is_empty());
        assert!(f.reader.review.line_say_all.is_none());
    }

    // ---- S-15: pointer rows for document positions and hits ------------------------------------

    fn pointer_reqs(fx: &ReaderEffects) -> Vec<crate::commands::PointerAtReq> {
        fx.iter()
            .filter_map(|e| match e {
                ReaderEffect::PointerAt(r) => Some(*r),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn s15_doc_pointer_rows_and_clicks_use_doc_action_first_and_the_join() {
        use crate::review::pointer::PointerRow;
        let mut f = fixture();
        let link = f.link;
        let link_text = f.link_text;
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: link_text,
            },
            ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
        );
        assert_eq!(
            f.reader.review_pointer_row(),
            PointerRow::Doc {
                doc: DocId(1),
                node: link_text,
                native: None
            }
        );
        assert_eq!(f.reader.review_pointer_row().locate(), None);

        // Left item click: the source-neutral activation request on the activation target,
        // no pointer.
        let mut fx = ReaderEffects::new();
        f.reader.mouse_item_click(Button::Left, &mut fx);
        assert_eq!(
            web_acts(&fx),
            vec![(
                link,
                DocAction::Activate(Activation::new(ActivateIntent::Primary))
            )]
        );
        assert!(pointer_reqs(&fx).is_empty());
        assert_eq!(said(&fx), ["Left click"]);

        // Right item click on a synthetic doc node (no native join): ContextMenu request,
        // no pointer fallback location.
        let mut fx = ReaderEffects::new();
        f.reader.mouse_item_click(Button::Right, &mut fx);
        assert_eq!(
            web_acts(&fx),
            vec![(
                link,
                DocAction::Activate(Activation::new(ActivateIntent::ContextMenu))
            )]
        );
        assert!(pointer_reqs(&fx).is_empty());
        assert_eq!(said(&fx), ["Right click"]);

        // A joined doc node: both buttons route through the source-neutral activation request
        // (Primary left, ContextMenu right); the pointer fallback remains the next rung.
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: link,
            },
            ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
        );
        assert_eq!(
            f.reader.review_pointer_row(),
            PointerRow::Doc {
                doc: DocId(1),
                node: link,
                native: Some(nk(1006))
            }
        );
        let mut fx = ReaderEffects::new();
        f.reader.mouse_item_click(Button::Left, &mut fx);
        assert_eq!(
            web_acts(&fx),
            vec![(
                link,
                DocAction::Activate(Activation::new(ActivateIntent::Primary))
            )]
        );
        let mut fx = ReaderEffects::new();
        f.reader.mouse_item_click(Button::Right, &mut fx);
        assert_eq!(
            web_acts(&fx),
            vec![(
                link,
                DocAction::Activate(Activation::new(ActivateIntent::ContextMenu))
            )]
        );
        assert!(pointer_reqs(&fx).is_empty());

        // item_click = pointer: the DocAction is skipped. With no pointer helper in the
        // fixture the command says why instead of sending the DocAction or a pointer request.
        let mut settings = (*f.reader.cmd.effective).clone();
        settings.mouse.item_click = gorca_config::ItemClick::Pointer;
        f.reader.cmd.effective = Arc::new(settings);
        let mut fx = ReaderEffects::new();
        f.reader.mouse_item_click(Button::Left, &mut fx);
        assert!(web_acts(&fx).is_empty());
        assert!(pointer_reqs(&fx).is_empty());
    }

    #[test]
    fn doc_item_click_falls_back_to_the_pointer_on_no_action() {
        let mut f = fixture();
        let link = f.link;
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: link,
            },
            ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
        );
        f.reader.handle(
            crate::ReaderMsg::Control(crate::ControlMsg::Pointer(crate::PointerMsg::Avail(
                gorca_output_api::PointerAvail::Ready { version: 2 },
            ))),
            f.now,
        );
        // Right item click: ContextMenu request first, then pointer fallback at the join.
        let mut fx = ReaderEffects::new();
        f.reader.mouse_item_click(Button::Right, &mut fx);
        assert_eq!(
            web_acts(&fx),
            vec![(
                link,
                DocAction::Activate(Activation::new(ActivateIntent::ContextMenu))
            )]
        );
        let fx = f.reader.handle(
            crate::ReaderMsg::Doc(DocNotice::ActionNoAction {
                doc: DocId(1),
                node: link,
            }),
            f.now,
        );
        let reqs = pointer_reqs(&fx);
        assert_eq!(reqs.len(), 1, "{fx:?}");
        assert_eq!(reqs[0].node, nk(1006));
        assert!(matches!(reqs[0].act, crate::AtAct::Click(Button::Right)));
        assert!(reqs[0].item.is_none());
        assert!(reqs[0].not_after.is_some());

        // review.activate: Primary request first, then a left pointer fallback.
        let fx = f.cmd(CoreCmd::ReviewActivate);
        assert_eq!(
            web_acts(&fx),
            vec![(
                link,
                DocAction::Activate(Activation::new(ActivateIntent::Primary))
            )]
        );
        let fx = f.reader.handle(
            crate::ReaderMsg::Doc(DocNotice::ActionNoAction {
                doc: DocId(1),
                node: link,
            }),
            f.now,
        );
        let reqs = pointer_reqs(&fx);
        assert_eq!(reqs.len(), 1, "{fx:?}");
        assert_eq!(reqs[0].node, nk(1006));
        assert!(matches!(reqs[0].act, crate::AtAct::Click(Button::Left)));
    }

    #[test]
    fn s15_flat_document_and_screen_positions_resolve_their_zone_targets() {
        use crate::review::model::{ReviewLines as _, ZoneTarget};
        use crate::review::pointer::PointerRow;
        let mut f = fixture();
        let link = f.link;
        let model = f.reader.doc_model_for(DocId(1)).unwrap();
        let lr = model
            .line_of(&ZoneTarget::Doc {
                doc: DocId(1),
                node: link,
            })
            .expect("the link is in the document lines");
        let pos = model.pos_at(lr.line, lr.zone, 0).unwrap();
        f.reader.review.doc = Some(model);
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: link,
            },
            ReviewPos::Document(Some(pos)),
        );
        assert_eq!(
            f.reader.review_pointer_row(),
            PointerRow::Doc {
                doc: DocId(1),
                node: link,
                native: Some(nk(1006))
            }
        );
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: link,
            },
            ReviewPos::Screen(Some(pos)),
        );
        assert_eq!(
            f.reader.review_pointer_row(),
            PointerRow::Doc {
                doc: DocId(1),
                node: link,
                native: Some(nk(1006))
            }
        );

        // review.activate on a Screen/Document position targets the zone's doc node.
        let fx = f.cmd(CoreCmd::ReviewActivate);
        assert_eq!(
            web_acts(&fx),
            vec![(
                link,
                DocAction::Activate(Activation::new(ActivateIntent::Primary))
            )]
        );
        // Desktop has no location.
        f.set_review(
            ReviewNode::Desktop,
            ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
        );
        let fx = f.cmd(CoreCmd::ReviewActivate);
        assert_eq!(said(&fx), ["no location"]);
        assert!(web_acts(&fx).is_empty());
    }

    #[test]
    fn s15_review_to_pointer_maps_a_hit_through_the_join_in_document_and_object_kind() {
        use crate::commands::PointerHit;
        let mut f = fixture();
        let link = f.link;
        // Enter Document review through the RV-3a entry.
        let _ = f.cmd(CoreCmd::ReviewCurLine);
        assert_eq!(f.cursor().kind(), ReviewKind::Document);
        let hit = PointerHit {
            surface: nk(1001),
            hit: nk(1006),
            point: (1.0, 1.0),
            stage: false,
        };
        let mut fx = ReaderEffects::new();
        f.reader.apply_pointer_hit(hit, f.now, &mut fx);
        let cur = f.cursor();
        assert_eq!(
            cur.nav,
            ReviewNode::Doc {
                doc: DocId(1),
                node: link
            }
        );
        assert!(matches!(cur.pos, ReviewPos::Document(Some(_))));
        assert!(
            said(&fx).iter().any(|s| s.contains("Docs")),
            "{:?}",
            said(&fx)
        );

        // Object kind on a joined native node uses its doc node.
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: f.root,
            },
            ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
        );
        let mut fx = ReaderEffects::new();
        f.reader.apply_pointer_hit(hit, f.now, &mut fx);
        assert_eq!(
            f.cursor().nav,
            ReviewNode::Doc {
                doc: DocId(1),
                node: link
            }
        );
        assert!(
            said(&fx).iter().any(|s| s.contains("Docs")),
            "{:?}",
            said(&fx)
        );
    }

    fn clipboard_texts(fx: &ReaderEffects) -> Vec<String> {
        fx.iter()
            .filter_map(|e| match e {
                ReaderEffect::Clipboard(crate::clipboard::ClipboardEffect::Set {
                    text, ..
                }) => Some(text.as_str().to_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn r6_m2_document_reverse_copy_is_inclusive_at_both_ends() {
        // Fresh fixture per case: every copy gets the clipboard queue's first request.
        let copy = |mark_delta: u32, cur_delta: u32| -> Vec<String> {
            let mut f = fixture();
            let root = f.root;
            let model = f.reader.doc_model_for(DocId(1)).expect("doc model");
            let off = model
                .with_doc(|d| super::doc_offset_of(d, f.body_text))
                .expect("body offset");
            let pos = |o: u32| model.pos_for_flat(o).expect("doc pos");
            let nav = ReviewNode::Doc {
                doc: DocId(1),
                node: root,
            };
            f.set_review(
                nav,
                ReviewPos::Document(Some(pos(off.saturating_add(mark_delta)))),
            );
            let fx = f.cmd(CoreCmd::ReviewCopyMark);
            assert_eq!(said(&fx), ["copy start mark set"]);
            f.set_review(
                nav,
                ReviewPos::Document(Some(pos(off.saturating_add(cur_delta)))),
            );
            clipboard_texts(&f.cmd(CoreCmd::ReviewCopy))
        };
        assert_eq!(copy(0, 3), ["Body"]);
        assert_eq!(copy(3, 0), ["Body"]);
        assert_eq!(copy(2, 0), ["Bod"]);
        assert_eq!(copy(3, 1), ["ody"]);
        assert_eq!(copy(3, 2), ["dy"]);
        assert_eq!(copy(1, 1), ["o"]);
    }

    #[test]
    fn review_activate_on_a_virtual_button_runs_the_offered_action() {
        use gorca_doc::web::{NodeData, NodeSpec, PropsPatch, SubtreeSpec};
        use gorca_model::sem::{SemEntry, SemFlags};
        use gorca_model::{
            ShowAs, SynthInfo, SynthKey, SynthKind, VActKind, VActOwner, VActStep, VActTarget,
            VAction, VActs,
        };
        use smallvec::SmallVec;

        let mut f = fixture();
        Arc::make_mut(&mut f.reader.cmd.effective).vactions.enabled = true;
        let host = f.link;
        let data = f
            .docs
            .get(DocId(1))
            .expect("doc")
            .read
            .with(|d| d.node(host).and_then(|v| v.data.cloned()));
        let mut nd = data.unwrap_or_default();
        let owner = VActOwner {
            id: Arc::from("example.test"),
            name: Arc::from("Example"),
            first_party: true,
            tainted: false,
        };
        let act = VAction {
            owner,
            id: 1,
            label: Arc::from("Delete"),
            kind: VActKind::Delete,
            primary: false,
            show: ShowAs::Button,
            steps: SmallVec::from_vec(vec![VActStep::Focus(VActTarget::Host)]),
            basis: 1,
        };
        nd.vacts = Some(Arc::new(VActs {
            actions: vec![act],
            selectors: Vec::new(),
        }));
        f.writer
            .apply(DocOp::SetProps {
                id: host,
                patch: PropsPatch {
                    data: Some(Some(Arc::new(nd))),
                    ..PropsPatch::default()
                },
            })
            .unwrap();
        let (parent, before) = {
            let h = f.docs.get(DocId(1)).expect("doc");
            h.read
                .with(|d| (d.parent(host).expect("host parent"), d.next_sibling(host)))
        };
        let mut sem = SemEntry::default();
        sem.sem.role = SemRole::Button;
        sem.sem.flags |= SemFlags::SYNTHETIC | SemFlags::ROLE_AUTHORED;
        sem.name = Some(Arc::from("Delete"));
        let info = SynthInfo {
            key: SynthKey::new("example.test", host.to_u64(), 1),
            kind: SynthKind::Button { host, action: 1 },
            plugin: Arc::from("example.test"),
            owner: Arc::from("Example"),
            tainted: false,
        };
        let node_data = NodeData {
            sem: Some(Arc::new(sem)),
            synth: Some(Arc::new(info)),
            ..NodeData::default()
        };
        let spec = NodeSpec::new(SemRole::Button)
            .name("Delete")
            .text("\u{FFFC}")
            .flags(NodeFlags::BREAK_BEFORE)
            .data(Arc::new(node_data));
        let out = f
            .writer
            .apply(DocOp::InsertSubtree {
                parent: Some(parent),
                before,
                subtree: Arc::new(SubtreeSpec::leaf(spec)),
            })
            .expect("insert virtual button");
        let button = out.created[0];
        f.writer.publish();

        // review.activate on the virtual button runs the core action, never a connector request.
        f.set_review(
            ReviewNode::Doc {
                doc: DocId(1),
                node: button,
            },
            ReviewPos::Object {
                offset: 0,
                text_line: None,
            },
        );
        let fx = f.cmd(CoreCmd::ReviewActivate);
        assert!(web_acts(&fx).is_empty(), "first press only warns: {fx:?}");
        assert!(
            said(&fx)
                .iter()
                .any(|s| s.to_lowercase().contains("press again")),
            "warning: {:?}",
            said(&fx)
        );
        assert!(matches!(
            f.reader.vact.run,
            crate::vact::VactRun::Confirming {
                gesture: crate::vact::ConfirmGesture::ReviewActivate,
                ..
            }
        ));
        let fx = f.cmd(CoreCmd::ReviewActivate);
        assert_eq!(web_acts(&fx), vec![(host, DocAction::Focus)], "{fx:?}");
        assert!(
            !fx.iter()
                .any(|e| matches!(e, ReaderEffect::ReviewAct { .. })),
            "a virtual button never reaches the connector: {fx:?}"
        );

        // review.move_focus refuses the synthetic node instead of sending it as DocAction::Focus.
        let fx = f.cmd(CoreCmd::ReviewMoveFocus);
        assert!(web_acts(&fx).is_empty(), "{fx:?}");
        assert!(
            !fx.iter()
                .any(|e| matches!(e, ReaderEffect::ReviewAct { .. })),
            "no connector action: {fx:?}"
        );
        assert!(
            said(&fx)
                .iter()
                .any(|s| s.to_lowercase().contains("move focus")),
            "refusal: {:?}",
            said(&fx)
        );
    }
}
