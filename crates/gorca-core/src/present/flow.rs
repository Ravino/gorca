// SPDX-License-Identifier: GPL-3.0-or-later
//! The `Focus`, `Reply` and `Timer` arms: focus settling, the mirror read of B-1 5.2, fetch on
//! miss, RV-1 revalidation (5.3), the removed-focus proof of life (5.5), the state-change
//! presenter S1 (5.6), presentation and the focused-application protection published once a
//! focus is validated.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_mirror::fill::{DemandOutcome, DemandWhy};
use gorca_model::{
    Epoch, NodeKey, NodeSnapshot, NodeView, PropMask, StructFlags, UttId, Utterance,
};
use gorca_rt::BudgetClass;

/// Focus changes closer together than this are a storm (held key, scripted walk, a list
/// scrolling under the pointer): hits are then held for [`STORM_HOLD`], so the last focus wins
/// and the speech server is not flooded with fragments. An isolated focus speaks at once.
pub const RAPID_FOCUS: Duration = Duration::from_millis(20);
/// How soon after an item's focus a focus event for its own menu is a popup-start echo.
pub const MENU_START_WINDOW: Duration = Duration::from_millis(100);
/// How long a hit in a storm waits for a newer focus to supersede it.
pub const STORM_HOLD: Duration = Duration::from_millis(4);

use super::PresentContext;
use super::log::{PresentRecord, PresentSource};
use super::node::spoken_name;
use crate::SpeechIntent;
use crate::focus::{FocusEffect, FocusMsg, FocusState, settle_delay};
use crate::nodekind::role_of;
use crate::reader::{
    DUPLICATE_FOCUS_WINDOW, FetchKind, FocusLaneMsg, QueryReply, RECONFIRM_KEY_INTERVAL, Reader,
    ReaderEffect, ReaderEffects, Reconfirm,
};
use gorca_model::sem::SemRole;

/// How long a focus whose fetch was refused as `Busy` waits before it is asked again, per
/// attempt. The immediate retry (N2) meets the same full queue of a flooded application (the
/// Shell opening the Alt+Tab switcher); a pause lets the queue drain. At most 3 further tries,
/// about 0.6 s in all, then the usual fallback.
const FOCUS_BACKOFF: [Duration; 3] = [
    Duration::from_millis(60),
    Duration::from_millis(150),
    Duration::from_millis(400),
];

/// A `Busy` focus fetch waiting for its next try (see [`FOCUS_BACKOFF`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FocusBackoff {
    pub node: NodeKey,
    pub epoch: Epoch,
    /// Tries made so far (index into [`FOCUS_BACKOFF`] of the next delay).
    pub attempt: usize,
    /// When the next try is due; `None` while one is in flight.
    pub due: Option<Instant>,
}

/// How long after presenting a nameless node its one late name re-read is made: a relation or
/// label child usually arrives within a few frames.
pub const NAME_RETRY_DELAY: Duration = Duration::from_millis(120);

/// How long after a focus a change of the focused node's name is still spoken: a page that sets
/// its label from a script after the focus event (a framework state update) is heard once the name
/// is there; later than that the focus is long over and a changing name is not news.
pub const NAME_FOLLOW_WINDOW: Duration = Duration::from_millis(2000);

/// A name that is nothing to say: empty, blank, or made only of private-use glyphs (an icon font
/// draws its symbol with a code point that speaks as nothing).
pub(crate) fn name_is_blank(name: Option<&str>) -> bool {
    gorca_present::name_is_blank(name)
}

/// A presented node without a name, waiting for its one late re-read.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NameRetry {
    pub node: NodeKey,
    pub epoch: Epoch,
    /// When the re-read is due; `None` once it is in flight.
    pub due: Option<Instant>,
}

/// Roles that are only meaningful with a name: speaking one bare ("button") is the symptom of a
/// late label.
pub(crate) fn needs_name(role: SemRole) -> bool {
    matches!(
        role,
        SemRole::Button
            | SemRole::Switch
            | SemRole::Checkbox
            | SemRole::Radio
            | SemRole::MenuItem
            | SemRole::MenuItemCheckbox
            | SemRole::MenuItemRadio
            | SemRole::Link
            | SemRole::Tab
            | SemRole::ListItem
            | SemRole::Option
            | SemRole::Combobox
    )
}

/// A correction replaces the earlier utterance only if less than this much time has passed
/// since it was submitted (ADR-0001 8.1: 150 ms of audio); otherwise it is a follow-up.
pub const REFINE_WINDOW: Duration = Duration::from_millis(150);

/// What the Reader remembers of its latest node presentation: the base of RV-1 comparisons, of
/// refines and of S1 speech.
#[derive(Clone, Debug)]
pub struct Presented {
    pub node: NodeKey,
    pub snap: Arc<NodeSnapshot>,
    pub utt: UttId,
    pub epoch: Epoch,
    pub at: Instant,
    /// How it was presented: a corrected utterance is built the same way.
    pub ctx: PresentContext,
}

/// The fields a focus presentation reads and a Reader fetch asks for: `PRESENT` without
/// `DESCRIPTION`, which no presenter speaks yet, plus `ATTRS` (M22a C1a: the semantic model's
/// attribute facts, one more call pipelined in the same batch, guarded by M-6b) and `PARENT`
/// (M2-2 / R3-M1: the fused app tree needs the snapshot parent to keep embedded-document
/// opacity and X-10 ancestry correct across focus/prefetch refreshes). Asking for `DESCRIPTION`
/// would add a call to the cold path for nothing.
///
/// The M-6b fallback switch is [`focus_fields_for`].
pub const FOCUS_FIELDS: PropMask = PropMask::PRESENT
    .difference(PropMask::DESCRIPTION)
    .union(PropMask::ATTRS)
    .union(PropMask::PARENT);

/// [`FOCUS_FIELDS`] without `ATTRS`: what the cold focus fetch asked for before M22a.
pub const FOCUS_FIELDS_LAZY: PropMask = PropMask::PRESENT
    .difference(PropMask::DESCRIPTION)
    .union(PropMask::PARENT);

/// The focus fetch mask for a switch position: [`FOCUS_FIELDS`], or [`FOCUS_FIELDS_LAZY`] when
/// the M-6b fallback is on. Pure; the Reader holds the position (`CoreConfig::lazy_attrs`).
pub const fn focus_fields_for(lazy: bool) -> PropMask {
    if lazy {
        FOCUS_FIELDS_LAZY
    } else {
        FOCUS_FIELDS
    }
}

/// What a focus presentation needs from a snapshot (B-1 5.2): `FOCUS_FIELDS`, minus `VALUE` when the
/// node is known to have neither a Value nor a Text interface, plus `RELATIONS` when it has no
/// name (a label may name it).
pub fn focus_need(n: &NodeSnapshot, lazy_attrs: bool) -> PropMask {
    let mut need = focus_fields_for(lazy_attrs);
    let caps = n.caps();
    if caps.is_known() && !(caps.has_value() || caps.has_text()) {
        need.remove(PropMask::VALUE);
    }
    if n.name().as_deref().is_none_or(str::is_empty) {
        need |= PropMask::RELATIONS;
    }
    // A field's help or error text is spoken after its value: asked for only once the role is
    // known to be a field (the cold path stays as measured, B-1).
    if matches!(
        role_of(n),
        SemRole::TextBox
            | SemRole::SearchBox
            | SemRole::PasswordBox
            | SemRole::Combobox
            | SemRole::SpinButton
    ) {
        need |= PropMask::DESCRIPTION;
    }
    need
}

/// The browse mode word in front of, and the line behind, a focus utterance (BM-5, W3).
fn apply_web_extra(
    u: &mut gorca_model::Utterance,
    word: Option<&'static str>,
    tail: &[crate::browse::present::Item],
    o: &gorca_speech::VerbalizeOpts,
) {
    use crate::browse::present::Item;
    let (lead, rest): (Vec<Item>, Vec<Item>) = tail
        .iter()
        .cloned()
        .partition(|i| matches!(i, Item::Lead(_)));
    let mut front: Vec<gorca_model::Segment> = Vec::new();
    if let Some(w) = word {
        front.push(gorca_model::Segment::new(
            Arc::from(w),
            gorca_model::SegmentKind::Text,
        ));
    }
    front.extend(crate::browse::present::segments(&lead, o));
    for (at, seg) in front.into_iter().enumerate() {
        u.segments.insert(at, seg);
    }
    u.segments
        .extend(crate::browse::present::segments(&rest, o));
}

impl Reader {
    pub(crate) fn on_focus(&mut self, f: FocusLaneMsg, now: Instant, fx: &mut ReaderEffects) {
        // A focus move cancels a pending find (ADR-0034 §2.5).
        self.find_cancel_pending();
        tracing::debug!(msg = ?f, "focus lane");
        match f {
            FocusLaneMsg::FocusChanged { node } => {
                self.progress.reset();
                self.indent.reset();
                self.menu_lead_snap = None;
                self.selection_node = None;
                self.focus_retried = None;
                self.focus_backoff = None;
                self.revalidate_retried = None;
                self.web_on_focus(node, fx);
                self.window_on_focus(node.app);
                self.begin_focus(node, now, fx);
            }
            FocusLaneMsg::ItemSelected { node } => {
                self.progress.reset();
                self.indent.reset();
                self.selection_node = Some(node);
                self.focus_backoff = None;
                self.begin_focus(node, now, fx);
            }
            FocusLaneMsg::NodeRemoved(n) => {
                self.progress.reset();
                self.indent.reset();
                self.drop_representation_surface(n, fx);
                self.text_node_gone(Some(n), None);
                self.apply_focus(FocusMsg::NodeRemoved(n), fx);
            }
            FocusLaneMsg::AppGone(a) => {
                self.progress.reset();
                self.indent.reset();
                self.drop_representation_app(a, fx);
                self.text_node_gone(None, Some(a));
                self.review_app_gone(a, fx);
                if let Some(f) = &self.focused_app {
                    f.forget(a);
                }
                self.apply_focus(FocusMsg::AppGone(a), fx);
            }
            FocusLaneMsg::AppHung(a) => self.apply_focus(FocusMsg::AppHung(a), fx),
            FocusLaneMsg::WindowActivated { window } => self.on_window_activated(window, fx),
            FocusLaneMsg::StateChanged { node, mask } => self.on_state_changed(node, mask, fx),
        }
    }

    /// The engine's "menu popup start" echo: Gecko fires an extra focus on a role=menu popup right
    /// after the focus on the item inside it. When the focus just presented is such a menu and
    /// another node held the focus an instant before, the menu is not the focus: the other node is
    /// focused again and carries the menu's words as its lead (`menu_lead`). True when `snap` was
    /// folded this way and must not be spoken as a focus of its own.
    pub(crate) fn menu_start_redirect_applies(&self, snap: &NodeSnapshot) -> bool {
        if !matches!(role_of(snap), SemRole::Menu | SemRole::Menubar)
            || self.selection_node.is_some()
            || !self.snap_is_web(snap)
        {
            return false;
        }
        let (Some((prev, prev_at)), Some((cur, cur_at))) = (self.menu_prev, self.last_focus) else {
            return false;
        };
        cur == snap.key()
            && prev.app == snap.key().app
            && cur_at.saturating_duration_since(prev_at) < MENU_START_WINDOW
    }

    fn menu_start_redirect(&mut self, snap: &Arc<NodeSnapshot>, fx: &mut ReaderEffects) -> bool {
        if !self.menu_start_redirect_applies(snap) {
            return false;
        }
        let Some((prev, _)) = self.menu_prev else {
            return false;
        };
        self.menu_lead_snap = Some((prev, Arc::clone(snap)));
        self.menu_prev = None;
        self.last_focus = None;
        let now = self.now;
        self.begin_focus(prev, now, fx);
        true
    }

    /// The words of the menu an item of a web page is entered through (name and role), spoken
    /// before the item when focus arrives from outside that menu: a popup opened by a button is
    /// announced as a menu, then its first item.
    fn menu_lead(
        &mut self,
        snap: &NodeSnapshot,
        id: UttId,
        epoch: Epoch,
    ) -> Option<Vec<gorca_model::Segment>> {
        let folded = self
            .menu_lead_snap
            .take()
            .filter(|(item, _)| *item == snap.key())
            .map(|(_, m)| m);
        if role_of(snap) != SemRole::MenuItem {
            return None;
        }
        let (is_bar, name) = if let Some(m) = folded {
            (role_of(&m) == SemRole::Menubar, m.name().clone()?)
        } else {
            let from = self.presented.as_ref().map(|p| p.node);
            self.web_menu_entered(snap.key(), from)?
        };
        Some(self.menu_lead_segments(snap.key(), is_bar, name, id, epoch))
    }

    /// A web menu item the document mirror does not know yet (a menu the page has just inserted)
    /// cannot tell which menu it opens: its presentation waits one flap delay for the mirror, once.
    pub(crate) fn menu_wait_for_mirror_applies(&self, snap: &NodeSnapshot) -> bool {
        role_of(snap) == SemRole::MenuItem
            && self.selection_node.is_none()
            && self.menu_waited != Some(snap.key())
            && self.menu_lead_snap.is_none()
            && self.snap_is_web(snap)
            && !self.web_knows(snap.key())
    }

    fn menu_wait_for_mirror(&mut self, snap: &NodeSnapshot, fx: &mut ReaderEffects) -> bool {
        if !self.menu_wait_for_mirror_applies(snap) {
            return false;
        }
        self.menu_waited = Some(snap.key());
        let until = self.now + crate::focus::FOCUS_FLAP_DELAY;
        let epoch = self.epoch.current();
        self.apply_focus(
            FocusMsg::FocusChanged {
                node: snap.key(),
                epoch,
                until,
            },
            fx,
        );
        fx.push(ReaderEffect::ArmTimer(until));
        true
    }

    pub(crate) fn begin_focus(&mut self, node: NodeKey, now: Instant, fx: &mut ReaderEffects) {
        // The focused application can select extension dictionaries and symbol tables (D5/S2).
        self.cmd.text_runtime_dirty = true;
        let previous = self.last_focus;
        if let Some((last, at)) = previous
            && last == node
            && now.saturating_duration_since(at) < DUPLICATE_FOCUS_WINDOW
        {
            self.duplicate_focus_dropped += 1;
            self.reconfirm_focus(node, fx);
            return;
        }
        self.menu_prev = previous.filter(|(p, _)| *p != node);
        self.braille.cached_focus = None;
        self.last_focus = Some((node, now));
        self.reconfirm = Reconfirm::Idle;
        self.timeout_charged = false;
        self.text_untrack("focus event");
        // Review follows the focus (ADR-0006 4.1) unless the user turned that off.
        self.review_focus_changed(fx);
        // The trigger gets its own sequence point: only a request issued after it can have
        // confirmed the mirror's content for this focus (RV-1, 5.3).
        self.focus_seq = self.dir.bump_seq(node.app);
        // The epoch advances first, so stale speech cancels now, not after δ (E-2).
        let epoch = self.epoch.advance();
        let view = self.dir.view(node).hit();
        let role = view.as_ref().map(|v| role_of(&v.snap));
        let rapid = previous.is_some_and(|(_, at)| now.saturating_duration_since(at) < RAPID_FOCUS);
        // Hits do not bypass the speech coalescer: in a storm they wait like a flapping role
        // does. Braille is a latest-wins visual observer (ADR-0009 section 6.6): a cached hit
        // whose delay is only STORM_HOLD renders its cached focus immediately, without changing
        // speech state or bypassing role settle_delay, gates, secrets or the cache/fetch rule.
        let hold = if view.is_some() && rapid {
            STORM_HOLD
        } else {
            Duration::ZERO
        };
        let settle = settle_delay(role);
        let until = now + settle.max(hold);
        self.apply_focus(FocusMsg::FocusChanged { node, epoch, until }, fx);
        if hold > Duration::ZERO
            && settle.is_zero()
            && matches!(self.mode, crate::mode::Mode::Focus)
            && let Some(v) = &view
            && self.focus_cached_presentable(v)
        {
            self.braille_request_cached_focus(&v.snap, epoch, fx);
        }
        if let FocusState::Settling { until, .. } = self.focus {
            if until <= now {
                self.apply_focus(FocusMsg::TimerElapsed { now }, fx);
            } else {
                fx.push(ReaderEffect::ArmTimer(until));
            }
        }
    }

    /// Present the focused `node` again (its first presentation never finished): the same path a
    /// focus event takes after the settle, under the current epoch.
    pub(crate) fn represent_focus(&mut self, node: NodeKey, fx: &mut ReaderEffects) {
        self.focus_retried = None;
        self.focus_backoff = None;
        let epoch = self.epoch.current();
        self.begin_present(node, epoch, fx);
    }

    /// Whether the application of `node` has not earned the protection yet (and `node` is a real
    /// focus, not a switcher selection). The grace of the previous application does not count:
    /// it ends, and only publishing makes the application current.
    pub(crate) fn protection_unearned(&self, node: NodeKey) -> bool {
        self.selection_node != Some(node)
            && self
                .focused_app
                .as_ref()
                .is_some_and(|f| f.get() != Some(node.app))
    }

    /// The application of a tracked terminal has just earned the protection (a late state read,
    /// the terminal watch, a re-validation). Text events that arrived while it was not protected
    /// were dropped by the app actor; if the terminal already has a baseline, ask the policy to
    /// read the screen again so the change is spoken now, not on the next key.
    fn term_protection_earned(&mut self, node: NodeKey, fx: &mut ReaderEffects) {
        if self.term_baseline_ready(node) {
            self.term_events_lost(fx);
        }
    }

    /// A repeated focus event for the node in focus. It is not presented again, but a toolkit
    /// that announces the focus before the widget says `FOCUSED` (the real VTE) repeats it once
    /// the state is true: read the state once, and `on_state_reply` earns the protection.
    pub(crate) fn reconfirm_focus(&mut self, node: NodeKey, fx: &mut ReaderEffects) {
        tracing::debug!(?node, state = ?self.reconfirm, unearned = self.protection_unearned(node), presented = ?self.presented.as_ref().map(|p| p.node), "repeated focus event");
        if self.reconfirm.node() == Some(node) || !self.protection_unearned(node) {
            return;
        }
        if self.presented.as_ref().is_some_and(|p| p.node == node) {
            self.ask_state(node, fx);
        } else {
            // The first presentation is still on its way; `speak_focus` asks when it is done.
            self.reconfirm = Reconfirm::Pending(node);
        }
    }

    /// A key press in the focused terminal whose application has not earned the protection: the
    /// reconfirm read failed or never ran, and nothing else restores it (the key publish is
    /// gone), so read the focus state again. Never a blind publish. Throttled by
    /// `RECONFIRM_KEY_INTERVAL` so a slow app is charged at most one timeout per interval.
    pub(crate) fn reconfirm_on_key(&mut self, node: NodeKey, fx: &mut ReaderEffects) {
        if !self.protection_unearned(node) {
            return;
        }
        let may_ask = match self.reconfirm {
            Reconfirm::Idle => true,
            Reconfirm::Failed(n, at) => {
                n != node || self.now.saturating_duration_since(at) >= RECONFIRM_KEY_INTERVAL
            }
            Reconfirm::Pending(_) | Reconfirm::Asked(_) | Reconfirm::Retried(_) => false,
        };
        if may_ask && self.presented.as_ref().is_some_and(|p| p.node == node) {
            self.counters.focus_reconfirm_key_reads += 1;
            self.ask_state(node, fx);
        }
    }

    /// The reply of a reconfirm read. True when it was one (the caller handles nothing more for
    /// a failure). A `Timeout`/`Busy` is retried once with a fresh deadline, but a `Timeout` only
    /// when no other timeout was charged to this focus (B-1 RR-1: at most two per focus, below
    /// the Hung threshold of three); the second failure leaves the state `Failed`, which a key
    /// press can reopen.
    fn reconfirm_failed(&mut self, r: &QueryReply, fx: &mut ReaderEffects) -> bool {
        use gorca_connector_api::BackendError as E;
        let Err(e) = &r.result else {
            if self.reconfirm.node() == Some(r.node) {
                // Answered. A reply that shows the node FOCUSED earns the protection (the
                // caller) and closes the read: if the protection is withdrawn later (an older
                // re-validation reply without FOCUSED), the terminal watch must be able to ask
                // again instead of finding the read "in flight" for the rest of the focus. A
                // reply that does not show FOCUSED leaves the state `Failed`, which the watch
                // asks again from on its backoff.
                let focused = r
                    .result
                    .as_ref()
                    .is_ok_and(|n| n.struct_state().contains(StructFlags::FOCUSED));
                self.reconfirm = if focused {
                    Reconfirm::Idle
                } else {
                    Reconfirm::Failed(r.node, self.now)
                };
            }
            return false;
        };
        let prior_timeout = self.timeout_charged;
        let retryable = match e {
            E::Timeout => {
                self.timeout_charged = true;
                !prior_timeout
            }
            E::Busy => true,
            E::Gone | E::NotSupported | E::Protocol(_) | E::Unresolved => false,
        };
        match self.reconfirm {
            Reconfirm::Asked(n) if n == r.node && retryable => {
                self.counters.focus_reconfirm_retries += 1;
                self.ask_state(r.node, fx);
                self.reconfirm = Reconfirm::Retried(r.node);
                true
            }
            Reconfirm::Asked(n) | Reconfirm::Retried(n) if n == r.node => {
                self.reconfirm = Reconfirm::Failed(n, self.now);
                true
            }
            Reconfirm::Idle
            | Reconfirm::Pending(_)
            | Reconfirm::Asked(_)
            | Reconfirm::Retried(_)
            | Reconfirm::Failed(..) => false,
        }
    }

    pub(crate) fn ask_state(&mut self, node: NodeKey, fx: &mut ReaderEffects) {
        tracing::debug!(?node, "focus reconfirm: reading the state");
        self.reconfirm = Reconfirm::Asked(node);
        self.counters.focus_reconfirms += 1;
        fx.push(Self::fetch_effect(
            node,
            STATE_READ,
            self.epoch.current(),
            FetchKind::StateChange,
        ));
    }

    pub(crate) fn apply_focus(&mut self, msg: FocusMsg, fx: &mut ReaderEffects) {
        let (next, effect) = self.focus.step(msg);
        self.focus = next;
        let Some(effect) = effect else { return };
        match effect {
            FocusEffect::BeginPresent { node, epoch } => self.begin_present(node, epoch, fx),
            FocusEffect::Speak { node, epoch } => {
                // Reached when `Presented` was stepped by `present`; the snapshot was already
                // turned into an utterance there, so nothing is left to do for `node`/`epoch`.
                let _ = (node, epoch);
            }
            FocusEffect::QueryActiveWindowFocus => fx.push(ReaderEffect::QueryActiveWindowFocus),
            FocusEffect::AnnounceNotResponding => {
                let text = gorca_i18n::t(gorca_i18n::MsgId::AppNotResponding);
                let mode = self.cmd.effective.sounds.error;
                self.emit_sound_message(mode, gorca_output_api::CueId::Error, text, fx);
            }
        }
    }

    fn fetch_effect(node: NodeKey, mask: PropMask, epoch: Epoch, kind: FetchKind) -> ReaderEffect {
        ReaderEffect::Fetch {
            node,
            mask,
            class: BudgetClass::Interactive,
            epoch,
            kind,
        }
    }

    /// Is a cached hit complete enough for the normal focus presentation without a NAME/ROLE
    /// fetch (the cache/fetch rule of `begin_present`)?
    fn focus_cached_presentable(&self, v: &NodeView) -> bool {
        let need = focus_need(&v.snap, self.lazy_attrs);
        let missing = need & !v.snap.have();
        let stale = v.stale & need;
        !(missing | stale).intersects(PropMask::NAME | PropMask::ROLE)
    }

    /// Is `node` the current focus or the focus candidate still settling?
    fn focus_is_current(&self, node: NodeKey) -> bool {
        match self.focus {
            FocusState::Settling { candidate, .. } => candidate == node,
            FocusState::Focused { node: n, .. } => n == node,
            FocusState::NoFocus | FocusState::Orphaned { .. } => false,
        }
    }

    /// B-1 5.2: read the mirror, lock-free. A hit for the purpose is presented from memory; a
    /// partial or stale read is presented too (tagged `may_refine`) unless NAME or ROLE is the
    /// problem, then the node is fetched and the reply presented. A removed key is not final
    /// (5.5): one Interactive proof-of-life fetch decides.
    fn begin_present(&mut self, node: NodeKey, epoch: Epoch, fx: &mut ReaderEffects) {
        match self.dir.view(node) {
            gorca_model::Lookup::Hit(v) => {
                let need = focus_need(&v.snap, self.lazy_attrs);
                let missing = need & !v.snap.have();
                let stale = v.stale & need;
                let outcome = if missing.is_empty() && stale.is_empty() {
                    DemandOutcome::Hit
                } else if stale.is_empty() {
                    DemandOutcome::Partial { missing }
                } else {
                    DemandOutcome::Stale { mask: stale }
                };
                if (missing | stale).intersects(PropMask::NAME | PropMask::ROLE) {
                    fx.push(Self::fetch_effect(
                        node,
                        focus_fields_for(self.lazy_attrs),
                        epoch,
                        FetchKind::Focus,
                    ));
                } else {
                    let source = match outcome {
                        DemandOutcome::Hit => PresentSource::Hit,
                        DemandOutcome::Partial { .. } => PresentSource::Partial,
                        DemandOutcome::Stale { .. } | DemandOutcome::Miss | DemandOutcome::Gone => {
                            PresentSource::Stale
                        }
                    };
                    // Speech first; the bookkeeping effects follow.
                    self.present_cached(&v, source, true, epoch, fx);
                }
                fx.push(ReaderEffect::Demand {
                    node,
                    why: DemandWhy::Focus,
                    outcome,
                });
            }
            gorca_model::Lookup::Miss => {
                // A node of a mirrored web document: speak it from the mirror now, then confirm
                // (RV-1); the cold fetch would cost a round trip into a possibly busy browser.
                if let Some(snap) = self.web_focus_snapshot(node) {
                    let v = NodeView {
                        snap: Arc::new(snap),
                        stale: PropMask::VALUE,
                        aged: true,
                    };
                    self.present_cached(&v, PresentSource::Stale, true, epoch, fx);
                    fx.push(ReaderEffect::Demand {
                        node,
                        why: DemandWhy::Focus,
                        outcome: DemandOutcome::Miss,
                    });
                    return;
                }
                fx.push(Self::fetch_effect(
                    node,
                    focus_fields_for(self.lazy_attrs),
                    epoch,
                    FetchKind::Focus,
                ));
                fx.push(ReaderEffect::Demand {
                    node,
                    why: DemandWhy::Focus,
                    outcome: DemandOutcome::Miss,
                });
            }
            gorca_model::Lookup::Gone => {
                // The key may come back (a reorder re-adds the same path): ask once (5.5).
                fx.push(Self::fetch_effect(
                    node,
                    focus_fields_for(self.lazy_attrs),
                    epoch,
                    FetchKind::Focus,
                ));
                fx.push(ReaderEffect::Demand {
                    node,
                    why: DemandWhy::Focus,
                    outcome: DemandOutcome::Gone,
                });
            }
        }
    }

    /// Present a node served from the mirror, tagged `may_refine`, and (RV-1) revalidate it
    /// unless the snapshot was confirmed by a request issued after the focus began.
    fn present_cached(
        &mut self,
        v: &NodeView,
        source: PresentSource,
        revalidate: bool,
        _epoch: Epoch,
        fx: &mut ReaderEffects,
    ) {
        self.counters.cached_presentations += 1;
        self.speak_focus(&v.snap, source, true, fx);
        // Only a request issued strictly after the focus began can have confirmed the content.
        let confirmed_after_trigger =
            v.snap.confirmed_seq() > self.focus_seq && v.stale.is_empty() && !v.aged;
        // A fresh snapshot that did not earn the protection (a prefetched window carries no
        // `FOCUSED` state) is still re-read: only the re-read can earn it (review F-1, path 4).
        let unearned = self.selection_node != Some(v.snap.key())
            && self
                .focused_app
                .as_ref()
                .is_some_and(|f| !f.protects(v.snap.key().app));
        if revalidate && (!confirmed_after_trigger || unearned) {
            self.counters.revalidations += 1;
            if matches!(
                role_of(&v.snap),
                SemRole::ListItem | SemRole::Option | SemRole::Row | SemRole::TreeItem
            ) {
                self.counters.revalidations_list_row += 1;
            }
            fx.push(Self::fetch_effect(
                v.snap.key(),
                focus_need(&v.snap, self.lazy_attrs),
                self.epoch.current(),
                FetchKind::Revalidate,
            ));
        }
    }

    /// `snap` with its fused entry carrying `name` too (a late name, an inferred label): the
    /// entry is what is spoken and what a later change is compared against.
    fn with_entry_name(&self, snap: &mut NodeSnapshot, name: &Arc<str>) {
        let mut e = (*self.fused_entry(snap)).clone();
        e.name = Some(Arc::clone(name));
        snap.sem_mut().entry = Some(Arc::new(e));
    }

    /// Step `Presented` for the snapshot's node and, if that produced the `Speak` effect, build
    /// the utterance from the snapshot at hand.
    pub(crate) fn present(&mut self, snap: &Arc<NodeSnapshot>, fx: &mut ReaderEffects) {
        self.speak_focus(snap, PresentSource::MissReply, false, fx);
    }

    /// Mark `id` as a secret utterance when `snap` is secret under the shared question: speech
    /// history, the viewer, repeat and copy refuse its text (ADR-0034 S-3/S-4, CH4). Speech
    /// itself still presents what the application exposes (PR-0).
    fn mark_secret_utt(&mut self, id: UttId, snap: &NodeSnapshot) {
        if snap.is_sensitive() || crate::present::node::is_secret(&self.fused_entry(snap), snap) {
            self.text.sensitive_utt = Some(id);
        }
    }

    fn speak_focus(
        &mut self,
        snap: &Arc<NodeSnapshot>,
        source: PresentSource,
        from_cache: bool,
        fx: &mut ReaderEffects,
    ) {
        if self.cmd.text_runtime_dirty {
            self.rebuild_text_runtime();
        }
        // M8b: a web node is spoken with what the document mirror knows about it (ARIA role,
        // current, haspopup, description, error text), which a focus fetch does not carry.
        let overlaid = self.spoken_snapshot(snap);
        let snap = &overlaid;
        if self.menu_start_redirect(snap, fx) || self.menu_wait_for_mirror(snap, fx) {
            return;
        }
        tracing::debug!(node = ?snap.key(), states = ?snap.state_names(), ?source, from_cache, "focus presented");
        let (next, effect) = self.focus.step(FocusMsg::Presented { node: snap.key() });
        self.focus = next;
        match effect {
            Some(FocusEffect::Speak { epoch, .. }) => {
                let id = self.utt_id();
                let ctx = if self.selection_node == Some(snap.key()) {
                    PresentContext::SelectedItem
                } else {
                    PresentContext::Focus
                };
                let built = if let Some(c) = self.braille.cached_focus.take()
                    && c.node == snap.key()
                    && c.epoch == epoch
                    && c.ctx == ctx
                    && c.policy
                    && c.snap.as_ref() == snap.as_ref()
                {
                    self.build_focus_from_ir(&c.ir, c.silent, id, epoch)
                } else {
                    self.build_focus(ctx, snap, id, epoch, true)
                };
                let super::node::Built {
                    utterance: mut u,
                    silent,
                    ir,
                } = built;
                self.mark_secret_utt(id, snap);
                if ctx == PresentContext::Focus
                    && let Some(lead) = self.menu_lead(snap, id, epoch)
                {
                    for (at, seg) in lead.into_iter().enumerate() {
                        u.segments.insert(at, seg);
                    }
                }
                let hold = ctx == PresentContext::Focus
                    && !silent
                    && self.window_lead_in(snap, epoch, &mut u);
                if from_cache {
                    // Every cache-served presentation may be refined by RV-1 (ADR-0001 8.1).
                    u.may_refine = true;
                }
                // Browse mode: the mode word rides on the focus utterance (BM-5), and the line
                // at the cursor follows a document's own focus speech (W3).
                self.web_learn_focus(snap, fx);
                let ann = self.web_take_announce();
                let word = ann.and_then(|a| a.word);
                let cue = ann.and_then(|a| a.cue);
                let tail = self.web_take_tail();
                apply_web_extra(&mut u, word, &tail, &self.verbalize_opts());
                self.web_extra = (word.is_some() || !tail.is_empty()).then_some((id, word, tail));
                // The context asserts `selected`, which the spoken text omits, so the log must
                // not carry a cached snapshot from before the event.
                let logged = match snap
                    .with_selected_for_log()
                    .filter(|_| ctx == PresentContext::SelectedItem)
                {
                    Some(c) => Arc::new(c),
                    None => Arc::clone(snap),
                };
                self.log_presentation(&u, &logged, source, None);
                self.presented = Some(Presented {
                    node: snap.key(),
                    snap: Arc::clone(snap),
                    utt: id,
                    epoch,
                    at: self.now,
                    ctx,
                });
                if silent {
                    // The policy says nothing for this node; the bookkeeping above stands.
                } else if self.web_suppress_focus(snap.key()) {
                } else {
                    let cap = self.capital_cue(&u);
                    let actions_cue = (self.cmd.effective.report.actions_hint
                        == gorca_config::ActionsHint::Cue
                        && self.node_has_vacts(snap.key()))
                    .then_some(gorca_output_api::CueId::Actions);
                    let chosen = crate::feedback::coalesce_cue(
                        cue.into_iter().chain(cap).chain(actions_cue),
                    );
                    if hold {
                        self.window_hold(u, chosen, fx);
                    } else {
                        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
                        if let Some(c) = chosen {
                            fx.push(ReaderEffect::Cue(c));
                        }
                        self.web_label_arm(snap, fx);
                    }
                }
                if !silent && self.focus_is_current(snap.key()) {
                    let braille_epoch = self.epoch.current();
                    self.braille_focus(&ir, snap, braille_epoch, fx);
                }
                fx.push(ReaderEffect::FocusSettled { node: snap.key() });
                self.name_retry_arm(snap, epoch, fx);
                if self.selection_node != Some(snap.key()) {
                    self.text_track(snap, fx);
                }
                // Protection from eviction is earned only here: the focus passed the state
                // machine, was presented, and the fetched node itself shows `FOCUSED`. A focus
                // event alone, from any application, proves nothing.
                if self.selection_node == Some(snap.key()) {
                    // A selected item in a switcher: not real focus, so the protection of the
                    // application that does hold focus stays as it is.
                } else if let Some(f) = &self.focused_app {
                    let st = snap.struct_state();
                    if st.contains(StructFlags::FOCUSED) && !st.is_defunct() {
                        f.publish(snap.key().app);
                    } else if from_cache && f.protects(snap.key().app) {
                        // Served from the cache inside the application that already owns the
                        // protection: the re-read that follows decides (a prefetched sibling
                        // never shows `FOCUSED`, and demoting for one round trip drops the
                        // app's text events).
                    } else {
                        // The Reader's focus is here now and could not be validated: protection
                        // must not stay with whoever held it before (fail closed).
                        f.demote();
                    }
                }
                if let Reconfirm::Pending(n) = self.reconfirm
                    && n == snap.key()
                {
                    // The presentation answered the reason for the pending reconfirm: ask the
                    // state once if the protection is still unearned, or close the read once it
                    // was earned, so a later withdrawal (a stale re-validation) can ask again.
                    if self.protection_unearned(n) {
                        self.ask_state(n, fx);
                    } else {
                        self.reconfirm = Reconfirm::Idle;
                    }
                }
            }
            Some(
                FocusEffect::BeginPresent { .. }
                | FocusEffect::QueryActiveWindowFocus
                | FocusEffect::AnnounceNotResponding,
            )
            | None => {}
        }
    }

    pub(crate) fn log_presentation(
        &self,
        u: &Utterance,
        snap: &Arc<NodeSnapshot>,
        source: PresentSource,
        refines: Option<UttId>,
    ) {
        if let Some(log) = &self.present_log {
            log.record(PresentRecord {
                t_ns: gorca_rt::monotonic_ns(),
                utt_id: u.id.0,
                epoch: u.epoch.0,
                source,
                may_refine: u.may_refine,
                refines: refines.map(|r| r.0),
                snap: Arc::clone(snap),
            });
        }
        gorca_rt::EVENTS.record(gorca_rt::EventKind::Present);
        if let Some(sink) = &self.presentation {
            let mut text = String::new();
            for (i, seg) in u.segments.iter().enumerate() {
                if i > 0 {
                    text.push_str(", ");
                }
                text.push_str(&seg.text);
            }
            sink.record(&text, snap.is_sensitive());
        }
    }

    pub(crate) fn on_reply(&mut self, r: QueryReply, fx: &mut ReaderEffects) {
        // E-3: results from a worker with an older epoch are dropped by whoever receives them.
        if r.epoch < self.epoch.current() {
            self.stale_replies_dropped += 1;
            // A key press advances the shared epoch while a reconfirm read is in flight: its
            // reply is dropped, and the read must not stay `Asked` for good (neither the terminal
            // watch nor a key would ever ask again). The node's state is simply still unknown.
            if r.kind == FetchKind::StateChange
                && matches!(self.reconfirm, Reconfirm::Asked(n) | Reconfirm::Retried(n) if n == r.node)
            {
                self.reconfirm = Reconfirm::Failed(r.node, self.now);
            }
            return;
        }
        if matches!(r.kind, FetchKind::Focus | FetchKind::Revalidate)
            && matches!(r.result, Err(gorca_connector_api::BackendError::Timeout))
        {
            self.timeout_charged = true;
        }
        match r.kind {
            FetchKind::Focus => self.on_focus_reply(r, fx),
            FetchKind::Revalidate => self.on_revalidated(&r, fx),
            FetchKind::StateChange => self.on_state_reply(&r, fx),
            FetchKind::Name => self.on_name_reply(&r, fx),
            // An answer to `info.where_am_i` and friends (CR-3), not a focus presentation.
            FetchKind::Info => {
                self.take_pending_reply(r.node, r.epoch, r.result.as_ref().ok().cloned(), fx);
            }
        }
    }

    fn on_focus_reply(&mut self, r: QueryReply, fx: &mut ReaderEffects) {
        match r.result {
            // A reply that says `defunct` is a removal: nothing is spoken from a dead key.
            Ok(snap) if snap.struct_state().is_defunct() => {
                self.apply_focus(FocusMsg::NodeRemoved(r.node), fx);
            }
            Ok(snap) => self.present(&snap, fx),
            // The object is gone for good (5.5): nothing from the cache may be spoken.
            Err(gorca_connector_api::BackendError::Gone) => {
                self.apply_focus(FocusMsg::NodeRemoved(r.node), fx);
            }
            // Timeout, Busy, Unresolved, ...: speak from the cache if there is anything
            // (`may_refine`); `Unresolved` is a miss, never a removal.
            Err(
                gorca_connector_api::BackendError::Timeout
                | gorca_connector_api::BackendError::NotSupported
                | gorca_connector_api::BackendError::Busy
                | gorca_connector_api::BackendError::Protocol(_)
                | gorca_connector_api::BackendError::Unresolved,
            ) => {
                if let gorca_model::Lookup::Hit(v) = self.dir.view(r.node) {
                    let src = if v.stale.is_empty() {
                        PresentSource::Partial
                    } else {
                        PresentSource::Stale
                    };
                    // The cache is all there is, so the re-read is what can still confirm it.
                    // After a Timeout the app is slow: a second request on the same deadline
                    // would double the timeouts charged to it (review RR-1), so none is asked;
                    // a later FOCUSED state re-read earns the protection (RR-2).
                    let ask_rv1 =
                        !matches!(r.result, Err(gorca_connector_api::BackendError::Timeout));
                    self.present_cached(&v, src, ask_rv1, r.epoch, fx);
                } else if self.web_focus_fallback(r.node, fx) {
                    // N2: a web node is spoken from the document mirror (name and role).
                } else if self.focus_retried != Some(r.node) {
                    // One more try with a fresh deadline.
                    self.focus_retried = Some(r.node);
                    fx.push(Self::fetch_effect(
                        r.node,
                        focus_fields_for(self.lazy_attrs),
                        r.epoch,
                        FetchKind::Focus,
                    ));
                } else if matches!(r.result, Err(gorca_connector_api::BackendError::Busy))
                    && self.focus_backoff_wait(r.node, r.epoch, fx)
                {
                    // Refused twice in a row: the application is flooded (the Shell opening
                    // the Alt+Tab switcher). Ask again after a pause, not at once.
                } else if self.selection_node == Some(r.node) {
                    // A switcher item that cannot be read says nothing: "unknown" for an
                    // item the user is only passing over is noise, and the next move speaks.
                    tracing::debug!(node = ?r.node, "selected item unreadable: silent");
                } else {
                    // Never stay silent on focus: say that nothing is known.
                    self.say(gorca_i18n::t(gorca_i18n::MsgId::FocusUnknown), fx);
                }
            }
        }
    }

    /// The snapshot as it is spoken: with its fused entry attached (the document's entry for a
    /// web node, M22b1 cut-over).
    pub(crate) fn spoken_snapshot(&self, snap: &Arc<NodeSnapshot>) -> Arc<NodeSnapshot> {
        self.with_fused_entry(snap)
    }

    /// A node presented without a name gets one late re-read (once per node, only for roles
    /// that need a name and only if the speech was not silenced by policy).
    fn name_retry_arm(&mut self, snap: &Arc<NodeSnapshot>, epoch: Epoch, fx: &mut ReaderEffects) {
        let nameless = name_is_blank(spoken_name(snap));
        if !nameless || !needs_name(role_of(snap)) || self.name_retried == Some(snap.key()) {
            return;
        }
        self.name_retried = Some(snap.key());
        let due = self.now + NAME_RETRY_DELAY;
        self.name_retry = Some(NameRetry {
            node: snap.key(),
            epoch,
            due: Some(due),
        });
        fx.push(ReaderEffect::ArmTimer(due));
    }

    /// The timer of [`Self::name_retry_arm`].
    pub(crate) fn name_retry_timer(&mut self, now: Instant, fx: &mut ReaderEffects) {
        let Some(r) = self.name_retry else { return };
        let Some(due) = r.due else { return };
        if r.epoch != self.epoch.current() {
            self.name_retry = None;
        } else if now < due {
            fx.push(ReaderEffect::ArmTimer(due));
        } else {
            self.name_retry = Some(NameRetry { due: None, ..r });
            fx.push(Self::fetch_effect(
                r.node,
                PropMask::NAME | PropMask::STATES,
                r.epoch,
                FetchKind::Name,
            ));
        }
    }

    /// The late re-read: speak the name alone when it has appeared (no role again).
    fn on_name_reply(&mut self, r: &QueryReply, fx: &mut ReaderEffects) {
        if self.name_retry.is_some_and(|n| n.node == r.node) {
            self.name_retry = None;
        }
        let Some(p) = self.presented.clone() else {
            return;
        };
        if p.node != r.node || p.epoch != r.epoch {
            return;
        }
        let Ok(new) = &r.result else { return };
        if new.struct_state().is_defunct() {
            return;
        }
        let Some(name) = new.name().as_deref().filter(|n| !name_is_blank(Some(n))) else {
            return;
        };
        if !name_is_blank(spoken_name(&p.snap)) {
            return;
        }
        let mut merged = (*p.snap).clone();
        merged.set_name(Some(name.into()));
        self.with_entry_name(&mut merged, &Arc::from(name));
        let merged = Arc::new(merged);
        let Some((mut u, ir)) =
            self.build_change_ir(&p.snap, &merged, p.ctx, self.epoch.current(), None)
        else {
            return;
        };
        u.id = self.utt_id();
        let id = u.id;
        self.mark_secret_utt(id, &merged);
        self.log_presentation(&u, &merged, PresentSource::StateChange, None);
        self.braille_change(&ir, &merged, self.epoch.current(), fx);
        self.presented = Some(Presented {
            node: p.node,
            snap: merged,
            utt: id,
            epoch: p.epoch,
            at: self.now,
            ctx: p.ctx,
        });
        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
    }

    /// A web control spoken without a name, of a kind Orca infers a label for, asks its document
    /// for one (C3b): the text next to it, picked by layout, with a deadline. The answer
    /// ([`Self::web_label_done`]) refines or follows the utterance; no answer leaves it as it was.
    fn web_label_arm(&mut self, snap: &Arc<NodeSnapshot>, fx: &mut ReaderEffects) {
        if !name_is_blank(spoken_name(snap)) || !gorca_doc::web::label::infers_for(role_of(snap)) {
            return;
        }
        let Some(b) = self.web.as_mut() else { return };
        let Some((doc, node)) = b.join.get(snap.key()) else {
            return;
        };
        b.label_req = b.label_req.wrapping_add(1);
        let req = b.label_req;
        b.label_pending = Some((req, snap.key()));
        fx.push(ReaderEffect::Web(crate::WebEffect::Label {
            doc,
            node,
            role: role_of(snap),
            req,
        }));
    }

    /// The inferred label of the control in focus is in the document's fused entry now (an S4
    /// fact, C3b): the document actor fused it and published it before it said so. Spoken plainly,
    /// as Orca speaks an inferred label: within the refine window it replaces the utterance (label
    /// first, then the role), later it follows as the name alone. Dropped when the focus has moved
    /// on or the control got a name meanwhile.
    pub(crate) fn web_label_done(&mut self, req: u32, fx: &mut ReaderEffects) {
        let Some(b) = self.web.as_mut() else { return };
        let Some((r, key)) = b.label_pending else {
            return;
        };
        if r != req {
            return;
        }
        b.label_pending = None;
        let Some(p) = self.presented.clone() else {
            return;
        };
        if p.node != key || p.epoch != self.epoch.current() || !name_is_blank(spoken_name(&p.snap))
        {
            return;
        }
        let merged = self.with_fused_entry(&p.snap);
        if name_is_blank(spoken_name(&merged)) {
            return;
        }
        let epoch = self.epoch.current();
        let refine = self.now.saturating_duration_since(p.at) < REFINE_WINDOW;
        let (mut u, source, ir) = if refine {
            let id = self.utt_id();
            let built = self.build_focus(p.ctx, &merged, id, epoch, false);
            let mut u = built.utterance;
            u.refines = Some(p.utt);
            if let Some((_, word, tail)) = self.web_extra.as_ref().filter(|e| e.0 == p.utt) {
                apply_web_extra(&mut u, *word, tail, &self.verbalize_opts());
            }
            self.counters.refined += 1;
            (u, PresentSource::Refine, built.ir)
        } else {
            let Some((mut u, ir)) =
                self.build_change_ir(&p.snap, &merged, p.ctx, epoch, Some(p.utt))
            else {
                return;
            };
            u.id = self.utt_id();
            self.counters.followups += 1;
            (u, PresentSource::Followup, ir)
        };
        u.may_refine = false;
        let id = u.id;
        self.mark_secret_utt(id, &merged);
        self.log_presentation(&u, &merged, source, Some(p.utt));
        self.presented = Some(Presented {
            node: p.node,
            snap: Arc::clone(&merged),
            utt: id,
            epoch,
            at: self.now,
            ctx: p.ctx,
        });
        if source == PresentSource::Refine {
            self.braille_focus(&ir, &merged, epoch, fx);
        } else {
            self.braille_change(&ir, &merged, epoch, fx);
        }
        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
    }

    /// Schedule the next delayed try of a `Busy` focus fetch. False when the tries are used up.
    fn focus_backoff_wait(&mut self, node: NodeKey, epoch: Epoch, fx: &mut ReaderEffects) -> bool {
        let attempt = match self.focus_backoff {
            Some(b) if b.node == node && b.epoch == epoch => b.attempt,
            Some(_) | None => 0,
        };
        let Some(delay) = FOCUS_BACKOFF.get(attempt) else {
            self.focus_backoff = None;
            return false;
        };
        let due = self.now + *delay;
        self.focus_backoff = Some(FocusBackoff {
            node,
            epoch,
            attempt: attempt + 1,
            due: Some(due),
        });
        fx.push(ReaderEffect::ArmTimer(due));
        true
    }

    /// The timer of [`Self::focus_backoff_wait`]: ask again when due, drop it when the focus has
    /// moved on, and arm again when the timer fired for another subsystem (N1).
    pub(crate) fn focus_backoff_timer(&mut self, now: Instant, fx: &mut ReaderEffects) {
        let Some(b) = self.focus_backoff else {
            return;
        };
        let Some(due) = b.due else {
            return;
        };
        if b.epoch != self.epoch.current() {
            self.focus_backoff = None;
        } else if now < due {
            fx.push(ReaderEffect::ArmTimer(due));
        } else {
            self.focus_backoff = Some(FocusBackoff { due: None, ..b });
            fx.push(Self::fetch_effect(
                b.node,
                focus_fields_for(self.lazy_attrs),
                b.epoch,
                FetchKind::Focus,
            ));
        }
    }

    /// RV-1: compare the fresh node with what was presented. A difference is a correction.
    fn on_revalidated(&mut self, r: &QueryReply, fx: &mut ReaderEffects) {
        let Some(p) = self.presented.clone() else {
            return;
        };
        if p.node != r.node || p.epoch != r.epoch {
            return;
        }
        // A focus served from the cache (a prefetched sibling, an earlier visit) shows
        // the states of its fetch, not `FOCUSED`, and was not trusted at presentation
        // (fail closed). The re-read is the proof: earn the protection now, or the
        // text events of the focused application would never reach the Reader.
        if self.selection_node != Some(r.node)
            && let Ok(new) = &r.result
            && let Some(f) = self.focused_app.clone()
        {
            let st = new.struct_state();
            if st.contains(StructFlags::FOCUSED) && !st.is_defunct() {
                let routed = f.protects(r.node.app);
                f.publish(r.node.app);
                if !routed {
                    self.term_protection_earned(r.node, fx);
                }
            } else if f.protects(r.node.app) {
                // The re-read answered: the node is not focused. What a cache-served
                // presentation left standing is withdrawn (fail closed).
                f.demote();
            }
        }
        // A web document's speech belongs to browse mode: the cursor line follows the focus
        // utterance and keys move it at once, so only a changed title is worth correcting (the
        // cache served the previous page). Other differences are counted, not spoken (M5).
        if role_of(&p.snap) == SemRole::DocumentWeb
            && let Ok(new) = &r.result
            && !new.struct_state().is_defunct()
            && p.snap.name() == new.name()
        {
            let after = self.with_entry_after(&p.snap, new);
            if self
                .build_change_ir(&p.snap, &after, p.ctx, self.epoch.current(), None)
                .is_none()
            {
                self.counters.revalidations_agreed += 1;
            } else {
                self.counters.revalidations_suppressed += 1;
            }
            return;
        }
        match &r.result {
            Ok(new) if new.struct_state().is_defunct() => {
                self.apply_focus(FocusMsg::NodeRemoved(r.node), fx);
            }
            Ok(new) => {
                let new = &self.with_entry_after(&p.snap, new);
                let Some((change, change_ir)) =
                    self.build_change_ir(&p.snap, new, p.ctx, r.epoch, Some(p.utt))
                else {
                    self.counters.revalidations_agreed += 1;
                    return;
                };
                let id = self.utt_id();
                let refine = self.now.saturating_duration_since(p.at) < REFINE_WINDOW
                    && r.epoch == self.epoch.current();
                let (mut u, source, ir) = if refine {
                    // Replace: the whole node again, interrupting the earlier utterance.
                    let built = self.build_focus(p.ctx, new, id, r.epoch, false);
                    let mut u = built.utterance;
                    u.refines = Some(p.utt);
                    if let Some((_, word, tail)) = self.web_extra.as_ref().filter(|e| e.0 == p.utt)
                    {
                        apply_web_extra(&mut u, *word, tail, &self.verbalize_opts());
                    }
                    self.counters.refined += 1;
                    (u, PresentSource::Refine, built.ir)
                } else {
                    self.counters.followups += 1;
                    let mut u = change;
                    u.id = id;
                    (u, PresentSource::Followup, change_ir)
                };
                u.may_refine = false;
                self.mark_secret_utt(id, new);
                self.log_presentation(&u, new, source, Some(p.utt));
                self.presented = Some(Presented {
                    node: p.node,
                    snap: Arc::clone(new),
                    utt: id,
                    epoch: r.epoch,
                    at: self.now,
                    ctx: p.ctx,
                });
                let braille_epoch = self.epoch.current();
                if refine {
                    self.braille_focus(&ir, new, braille_epoch, fx);
                } else {
                    self.braille_change(&ir, new, braille_epoch, fx);
                }
                fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
            }
            // The node vanished between presenting and checking: the focus machine decides.
            Err(gorca_connector_api::BackendError::Gone) => {
                self.apply_focus(FocusMsg::NodeRemoved(r.node), fx);
            }
            // A timed-out re-read is not repeated: the app is slow, and a retry would double the
            // timeouts charged to it (review RR-1). A later FOCUSED state re-read earns the
            // protection (RR-2).
            Err(gorca_connector_api::BackendError::Timeout) => {}
            // Any other failure of the re-read: it is the only thing that can confirm a
            // cache-served focus (protection, text events), so it is asked once more, and only
            // while the protection is still unearned.
            Err(
                gorca_connector_api::BackendError::NotSupported
                | gorca_connector_api::BackendError::Busy
                | gorca_connector_api::BackendError::Protocol(_)
                | gorca_connector_api::BackendError::Unresolved,
            ) => {
                let unearned = self
                    .focused_app
                    .as_ref()
                    .is_some_and(|f| !f.protects(r.node.app));
                if unearned && self.revalidate_retried != Some(r.node) {
                    self.revalidate_retried = Some(r.node);
                    fx.push(Self::fetch_effect(
                        r.node,
                        focus_fields_for(self.lazy_attrs),
                        r.epoch,
                        FetchKind::Revalidate,
                    ));
                }
            }
        }
    }

    /// S1: the focused node's state or value changed.
    fn on_state_changed(&mut self, node: NodeKey, mask: PropMask, fx: &mut ReaderEffects) {
        let Some(p) = &self.presented else { return };
        if p.node != node {
            return;
        }
        // A name-only change is news only right after the focus (see `NAME_FOLLOW_WINDOW`).
        // Outside web documents only a node spoken without a name follows: a title-like name
        // that changes after commands (a terminal) must not be echoed.
        if !mask.intersects(PropMask::STATES | PropMask::VALUE) {
            let soon = self.last_focus.is_some_and(|(n, at)| {
                n == node && self.now.saturating_duration_since(at) < NAME_FOLLOW_WINDOW
            });
            let eligible = name_is_blank(p.snap.name().as_deref())
                || self
                    .web
                    .as_ref()
                    .is_some_and(|b| b.web_apps.contains(&node.app));
            if !soon || !eligible {
                return;
            }
        }
        fx.push(ReaderEffect::Demand {
            node,
            why: DemandWhy::StateChange,
            outcome: DemandOutcome::Stale { mask },
        });
        fx.push(Self::fetch_effect(
            node,
            STATE_READ,
            self.epoch.current(),
            FetchKind::StateChange,
        ));
    }

    fn on_state_reply(&mut self, r: &QueryReply, fx: &mut ReaderEffects) {
        tracing::debug!(node = ?r.node, states = ?r.result.as_ref().map(|n| n.state_names()), presented = ?self.presented.as_ref().map(|p| p.node), "state reply");
        let Some(p) = self.presented.clone() else {
            return;
        };
        if p.node != r.node {
            return;
        }
        let epoch = self.epoch.current();
        if r.epoch != epoch || !self.focus_is_current(p.node) {
            return;
        }
        let new = match &r.result {
            Ok(n) if n.struct_state().is_defunct() => {
                self.progress.forget(r.node);
                self.apply_focus(FocusMsg::NodeRemoved(r.node), fx);
                return;
            }
            Ok(n) => n,
            Err(gorca_connector_api::BackendError::Gone) => {
                self.progress.forget(r.node);
                self.apply_focus(FocusMsg::NodeRemoved(r.node), fx);
                return;
            }
            Err(_) => {
                self.progress.forget(r.node);
                self.reconfirm_failed(r, fx);
                return;
            }
        };
        self.reconfirm_failed(r, fx);
        // A re-read that shows the node FOCUSED is the proof a failed RV-1 never delivered
        // (review RR-2): earn the protection now.
        if self.selection_node != Some(r.node)
            && new.struct_state().contains(StructFlags::FOCUSED)
            && let Some(f) = self.focused_app.clone()
        {
            let routed = f.protects(r.node.app);
            f.publish(r.node.app);
            if !routed {
                self.term_protection_earned(r.node, fx);
            }
        }
        // A terminal that is not (yet) focused says nothing of its own title-like name changing
        // (`on_state_changed` keeps that silent too): the watch reads it only for `FOCUSED`.
        if role_of(&p.snap) == SemRole::Terminal
            && !new.struct_state().contains(StructFlags::FOCUSED)
        {
            return;
        }
        let new = &self.with_entry_after(&p.snap, new);
        // Progress role (ADR-0017 CU-7): when progress reporting is on and the new value parses
        // as a percentage, the tracker (rate-limited) owns the announcement instead of the
        // generic change speech. A non-percent or missing value clears the tracker and falls
        // through to the ordinary value-change speech (SF-6).
        if matches!(role_of(new), SemRole::ProgressBar | SemRole::Meter)
            && self.cmd.effective.report.progress != gorca_config::ProgressReport::Off
        {
            let old = crate::present::value_text(p.snap.value().as_ref());
            let val = crate::present::value_text(new.value().as_ref());
            if old != val {
                let text = val.as_deref();
                let percent = text.and_then(crate::progress::parse_percent);
                if percent.is_some() {
                    if let Some(pct) = self.progress_observe(r.node, text) {
                        self.emit_progress(pct, fx);
                    }
                    self.presented = Some(Presented {
                        node: p.node,
                        snap: Arc::clone(new),
                        utt: p.utt,
                        epoch: p.epoch,
                        at: p.at,
                        ctx: p.ctx,
                    });
                    return;
                }
                // Unknown, indeterminate or removed value: reset this node's tracker.
                self.progress_observe(r.node, text);
            }
        }
        let Some((mut u, ir)) = self.build_change_ir(&p.snap, new, p.ctx, epoch, None) else {
            return;
        };
        u.id = self.utt_id();
        let id = u.id;
        self.counters.state_changes_spoken += 1;
        self.mark_secret_utt(id, new);
        self.log_presentation(&u, new, PresentSource::StateChange, None);
        self.presented = Some(Presented {
            node: p.node,
            snap: Arc::clone(new),
            utt: id,
            epoch: p.epoch,
            at: self.now,
            ctx: p.ctx,
        });
        self.braille_change(&ir, new, epoch, fx);
        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
    }
}

/// What a state-change read asks for. The role is part of it: the check, press, select and
/// availability groups of the source record are only known when the role was read with the states
/// (the same states mean different things on a check box and on a label), so without it the new
/// state would never reach the fused entry and a change would be silent.
const STATE_READ: PropMask = PropMask::ROLE
    .union(PropMask::STATES)
    .union(PropMask::VALUE)
    .union(PropMask::NAME)
    .union(PropMask::PARENT);

/// Whether a context does not speak `selected`, so its change is not a correction.
pub(super) fn skip_selected(ctx: PresentContext) -> bool {
    match ctx {
        PresentContext::Focus => false,
        PresentContext::SelectedItem => true,
    }
}
