// SPDX-License-Identifier: GPL-3.0-or-later
//! Reader-side braille state and presentation builders (ADR-0009 sections 6, 7 and 9).
//!
//! Every presentation here is derived from the same IR/line source as the corresponding speech
//! presentation; the builder skips all work when the link is not Ready, and secrets fail closed
//! to a withheld marker before any content reaches the helper.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_braille::{
    Anchor, BrailleControl, BraillePresentation, CellRoute, Join, LangTag, PresentId, PresentKind,
    Region, RouteMap, Selection, StyleHint,
};
use gorca_i18n::{MsgId as M, msg};
use gorca_model::{DocId, Epoch, NodeKey, NodeSnapshot};
use gorca_output_api::{BrailleLink, BrailleNotice, BrailleOut};
use gorca_present::Redacted;
use gorca_present::{BrailleRenderCtx, hidden_marker, render_braille};

use crate::browse::present::Item;
use crate::mode::{Mode, ModeMsg, ReviewFrom};
use crate::present::PresentContext;
use crate::reader::{BrailleEffect, BrailleMsg, Reader, ReaderEffect, ReaderEffects};
use crate::review::model::{LineModel, LineSource};
use crate::review::{ReviewLines, ReviewNode, ReviewPos};

/// Presentation gates consumed by `BrailleSettings` (ADR-0009 section 6.2).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum BrailleGate {
    Focus,
    Change,
    Notice,
}

/// Braille trailing coalescing window (ADR-0009 section 6.6): at most one build/Show per 2 ms.
pub(crate) const BRAILLE_COALESCE: Duration = Duration::from_millis(2);

/// The latest visual state waiting for the shared trailing coalescing slot (focus/caret).
pub(crate) enum BraillePending {
    Focus {
        node: NodeKey,
        epoch: Epoch,
        snap: Arc<NodeSnapshot>,
    },
    Caret {
        node: NodeKey,
        caret: u32,
    },
}

/// Which visual channel committed a Show; only a commit on the same channel supersedes a pending
/// state (a notice/info/change flash leaves a queued focus or caret to render at its deadline).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum BrailleCommitChannel {
    Focus(NodeKey),
    Caret(NodeKey),
    Other,
}

/// The focus IR composed for an immediate cached-focus braille frame, kept for the settled speech
/// presentation so extension `present` and policy hooks run once per focus (ADR-0009 section 6.6).
pub(crate) struct CachedFocus {
    pub(crate) node: NodeKey,
    pub(crate) epoch: Epoch,
    pub(crate) ctx: PresentContext,
    pub(crate) policy: bool,
    pub(crate) snap: Arc<NodeSnapshot>,
    pub(crate) ir: gorca_present::PresIr,
    pub(crate) silent: bool,
}

/// Reader-side braille state: the installed sink, the last link state, presentation ids and the
/// last presentation (re-emitted when the link becomes Ready again).
pub(crate) struct BrailleState {
    pub out: Option<Arc<dyn BrailleOut>>,
    pub link: BrailleLink,
    pub next_id: u64,
    pub last: Option<Arc<BraillePresentation>>,
    pub pending: Option<BraillePending>,
    pub pending_deadline: Option<Instant>,
    pub cached_focus: Option<CachedFocus>,
    pub last_show: Option<Instant>,
    pub route_stale: u64,
    pub route_denied: u64,
    pub shows: u64,
    pub shows_duplicate: u64,
    pub shows_withheld: u64,
    pub notices_spoken: u64,
}

impl BrailleState {
    pub(crate) fn new() -> Self {
        Self {
            out: None,
            link: BrailleLink::Disabled,
            next_id: 0,
            last: None,
            pending: None,
            pending_deadline: None,
            cached_focus: None,
            last_show: None,
            route_stale: 0,
            route_denied: 0,
            shows: 0,
            shows_duplicate: 0,
            shows_withheld: 0,
            notices_spoken: 0,
        }
    }

    pub(crate) fn alloc_id(&mut self) -> PresentId {
        self.next_id = self.next_id.wrapping_add(1);
        PresentId(self.next_id)
    }
}

impl std::fmt::Debug for BrailleState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrailleState")
            .field("link", &self.link)
            .field("next_id", &self.next_id)
            .field("shows", &self.shows)
            .finish_non_exhaustive()
    }
}

impl Default for BrailleState {
    fn default() -> Self {
        Self::new()
    }
}

/// Reader-side braille counters (ADR-0009 section 9.2), exposed for logs and diagnostics.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct BrailleCounters {
    pub shows: u64,
    pub shows_duplicate: u64,
    pub shows_withheld: u64,
    pub route_stale: u64,
    pub route_denied: u64,
    pub notices_spoken: u64,
}

impl Reader {
    /// Install a braille output sink (ADR-0009 section 6.1).
    #[must_use]
    pub fn with_braille_out(mut self, out: Arc<dyn BrailleOut>) -> Reader {
        self.braille.link = out.link();
        self.braille.out = Some(out);
        self
    }

    /// Snapshot of the Reader-side braille counters.
    pub(crate) fn braille_counters(&self) -> BrailleCounters {
        BrailleCounters {
            shows: self.braille.shows,
            shows_duplicate: self.braille.shows_duplicate,
            shows_withheld: self.braille.shows_withheld,
            route_stale: self.braille.route_stale,
            route_denied: self.braille.route_denied,
            notices_spoken: self.braille.notices_spoken,
        }
    }

    /// The current link snapshot, read atomically from the output sink (ADR-0009 6.1).
    pub(crate) fn braille_link(&self) -> BrailleLink {
        self.braille
            .out
            .as_ref()
            .map_or_else(|| self.braille.link.clone(), |out| out.link())
    }

    /// True when presentations may be built: a sink is installed, braille is enabled and the
    /// display link is Ready (one atomic load from the sink, not the droppable State messages).
    pub(crate) fn braille_ready(&self) -> bool {
        self.cmd.effective.braille.enabled
            && self
                .braille
                .out
                .as_ref()
                .is_some_and(|out| out.link().is_ready())
    }

    /// True when a gate allows building a presentation.
    pub(crate) fn braille_gate(&self, gate: BrailleGate) -> bool {
        let s = &self.cmd.effective.braille;
        match gate {
            BrailleGate::Focus => s.focus,
            BrailleGate::Change => s.change,
            BrailleGate::Notice => s.flash,
        }
    }

    fn braille_ui() -> (gorca_i18n::Lang, LangTag, &'static str) {
        let lang = gorca_i18n::language();
        (lang, LangTag::from_tag(lang.code()), lang.code())
    }

    /// Emit a built presentation: assign its PresentId, enforce bounds, remember it and send the
    /// non-blocking Show effect.
    pub(crate) fn braille_commit(
        &mut self,
        presentation: BraillePresentation,
        fx: &mut ReaderEffects,
    ) {
        let _ = self.braille_commit_inner(presentation, false, BrailleCommitChannel::Other, fx);
    }

    /// Commit a built presentation; with `dedupe`, suppress and count a Show whose visual state
    /// equals the last one (same epoch, regions, cursor, selection, flags), ADR-0009 section 6.6.
    /// A pending state survives a commit on another channel and is rescheduled from this Show's
    /// time; only a newer state on the same channel supersedes it.
    fn braille_commit_inner(
        &mut self,
        mut presentation: BraillePresentation,
        dedupe: bool,
        channel: BrailleCommitChannel,
        fx: &mut ReaderEffects,
    ) -> bool {
        let _truncated = presentation.apply_limits();
        let supersedes = match channel {
            BrailleCommitChannel::Focus(node) => matches!(
                self.braille.pending,
                Some(BraillePending::Focus { node: n, .. }) if n == node
            ),
            BrailleCommitChannel::Caret(node) => matches!(
                self.braille.pending,
                Some(BraillePending::Caret { node: n, .. }) if n == node
            ),
            BrailleCommitChannel::Other => false,
        };
        if dedupe
            && self
                .braille
                .last
                .as_ref()
                .is_some_and(|last| same_visual(last, &presentation))
        {
            self.braille.shows_duplicate = self.braille.shows_duplicate.saturating_add(1);
            if supersedes {
                self.braille.pending = None;
                self.braille.pending_deadline = None;
            }
            return false;
        }
        presentation.id = self.braille.alloc_id();
        let arc = Arc::new(presentation);
        if arc.withheld {
            self.braille.shows_withheld = self.braille.shows_withheld.saturating_add(1);
        }
        self.braille.shows = self.braille.shows.saturating_add(1);
        self.braille.last = Some(Arc::clone(&arc));
        self.braille.last_show = Some(self.now);
        if supersedes {
            self.braille.pending = None;
            self.braille.pending_deadline = None;
        } else if self.braille.pending.is_some() {
            // The window is measured from the newest Show: a notice/info/change inside it
            // reschedules the queued focus/caret from now instead of dropping it.
            let deadline = self.now + BRAILLE_COALESCE;
            if self.braille.pending_deadline != Some(deadline) {
                self.braille.pending_deadline = Some(deadline);
                fx.push(ReaderEffect::ArmTimer(deadline));
            }
        }
        fx.push(ReaderEffect::Braille(BrailleEffect::Show(arc)));
        true
    }

    /// Build and show the withheld presentation (`braille-hidden`, no route/cursor/selection).
    pub(crate) fn braille_show_withheld(
        &mut self,
        kind: PresentKind,
        epoch: Epoch,
        fx: &mut ReaderEffects,
    ) {
        self.braille_show_withheld_impl(kind, epoch, false, BrailleCommitChannel::Other, fx);
    }

    fn braille_show_withheld_impl(
        &mut self,
        kind: PresentKind,
        epoch: Epoch,
        dedupe: bool,
        channel: BrailleCommitChannel,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() {
            return;
        }
        let (_lang, tag, code) = Self::braille_ui();
        let mut p = BraillePresentation::withheld(tag, hidden_marker(code));
        p.kind = kind;
        p.epoch = epoch;
        p.flash = false;
        let _ = self.braille_commit_inner(p, dedupe, channel, fx);
    }

    /// Render a redacted IR and commit the resulting presentation.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn braille_show_ir_full(
        &mut self,
        kind: PresentKind,
        epoch: Epoch,
        ir: &Redacted,
        node: NodeKey,
        style: StyleHint,
        caret: Option<u32>,
        selection: Option<(u32, u32)>,
        flash: bool,
        withheld: bool,
        fx: &mut ReaderEffects,
    ) {
        self.braille_show_ir_impl(
            kind,
            epoch,
            ir,
            node,
            style,
            caret,
            selection,
            flash,
            withheld,
            false,
            BrailleCommitChannel::Other,
            fx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn braille_show_ir_impl(
        &mut self,
        kind: PresentKind,
        epoch: Epoch,
        ir: &Redacted,
        node: NodeKey,
        style: StyleHint,
        caret: Option<u32>,
        selection: Option<(u32, u32)>,
        flash: bool,
        withheld: bool,
        dedupe: bool,
        channel: BrailleCommitChannel,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() {
            return;
        }
        if withheld {
            self.braille_show_withheld_impl(kind, epoch, dedupe, channel, fx);
            return;
        }
        let (_lang, tag, code) = Self::braille_ui();
        let verbosity = self.cmd.effective.braille.verbosity;
        let ctx = BrailleRenderCtx {
            ui_lang: code,
            verbosity,
            node,
            style,
            caret,
            selection,
        };
        let rendered = render_braille(ir, &ctx);
        if rendered.withheld {
            self.braille_show_withheld_impl(kind, epoch, dedupe, channel, fx);
            return;
        }
        if rendered.regions.is_empty() {
            return;
        }
        let mut p = BraillePresentation::new(PresentId(0), epoch, kind, tag, rendered.regions);
        if let Some(cursor) = rendered.cursor {
            p = p.with_cursor(cursor);
        }
        if let Some(sel) = rendered.selection {
            p = p.with_selection(sel);
        }
        if flash {
            p = p.with_flash(true);
        }
        let _ = self.braille_commit_inner(p, dedupe, channel, fx);
    }

    /// Show a single plain-text region (notices, info answers).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn braille_show_text(
        &mut self,
        kind: PresentKind,
        epoch: Epoch,
        text: &str,
        style: StyleHint,
        flash: bool,
        route: Option<RouteMap>,
        cursor: Option<Anchor>,
        selection: Option<Selection>,
        fx: &mut ReaderEffects,
    ) {
        self.braille_show_text_impl(
            kind,
            epoch,
            text,
            style,
            flash,
            route,
            cursor,
            selection,
            false,
            BrailleCommitChannel::Other,
            fx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn braille_show_text_impl(
        &mut self,
        kind: PresentKind,
        epoch: Epoch,
        text: &str,
        style: StyleHint,
        flash: bool,
        route: Option<RouteMap>,
        cursor: Option<Anchor>,
        selection: Option<Selection>,
        dedupe: bool,
        channel: BrailleCommitChannel,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() || text.is_empty() {
            return;
        }
        let (_lang, tag, _code) = Self::braille_ui();
        let mut region = Region::new(Arc::<str>::from(text))
            .with_lang(tag.clone())
            .with_style(style);
        if let Some(r) = route {
            region = region.with_route(r);
        }
        let mut p = BraillePresentation::new(PresentId(0), epoch, kind, tag, [region]);
        if let Some(c) = cursor {
            p = p.with_cursor(c);
        }
        if let Some(s) = selection {
            p = p.with_selection(s);
        }
        if flash {
            p = p.with_flash(true);
        }
        let _ = self.braille_commit_inner(p, dedupe, channel, fx);
    }

    /// Flash a notice/confirmation text when `braille.flash` is on.
    pub(crate) fn braille_notice_text(&mut self, text: &str, fx: &mut ReaderEffects) {
        if !self.braille_ready() || !self.braille_gate(BrailleGate::Notice) {
            return;
        }
        let epoch = self.epoch.current();
        self.braille_show_text(
            PresentKind::Notice,
            epoch,
            text,
            StyleHint::Auto,
            true,
            None,
            None,
            None,
            fx,
        );
    }

    /// Flash a redacted notice IR (`Reason::Notice`) when `braille.flash` is on; a secret notice
    /// is withheld instead of flashed.
    pub(crate) fn braille_notice_ir(
        &mut self,
        ir: &Redacted,
        node: NodeKey,
        withheld: bool,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() {
            return;
        }
        if withheld {
            let epoch = self.epoch.current();
            self.braille_show_withheld(PresentKind::Notice, epoch, fx);
            return;
        }
        if !self.braille_gate(BrailleGate::Notice) {
            return;
        }
        let epoch = self.epoch.current();
        self.braille_show_ir_full(
            PresentKind::Notice,
            epoch,
            ir,
            node,
            StyleHint::Auto,
            None,
            None,
            true,
            false,
            fx,
        );
    }

    /// Emit the current BrailleConfig and rebuild the current presentation if Ready.
    pub(crate) fn braille_on_settings(&mut self, fx: &mut ReaderEffects) {
        let s = &self.cmd.effective.braille;
        let code = gorca_i18n::language().code();
        let (cfg, issues) = s.to_config(code);
        for issue in issues {
            tracing::warn!(issue = %issue, "braille table override");
        }
        let enabled = s.enabled;
        if self.braille.out.is_none() {
            return;
        }
        fx.push(ReaderEffect::Braille(BrailleEffect::Configure(Arc::new(
            cfg,
        ))));
        if !enabled {
            self.braille.last = None;
            return;
        }
        let link = self.braille_link();
        if !link.is_ready() {
            return;
        }
        self.braille_represent(fx);
    }

    /// Rebuild and re-show the current presentation (settings change or link recovery).
    pub(crate) fn braille_represent(&mut self, fx: &mut ReaderEffects) {
        if !self.braille_ready() {
            return;
        }
        match self.mode {
            Mode::Review { .. } => {
                self.braille_review_current(fx);
                return;
            }
            Mode::Browse { .. } => {
                self.braille_browse_current(fx);
                return;
            }
            Mode::Chooser { .. } => {
                self.braille_chooser_represent(fx);
                return;
            }
            Mode::Prompt { .. } => {
                self.braille_prompt_represent(fx);
                return;
            }
            Mode::Focus | Mode::PassThrough { .. } | Mode::InputHelp { .. } | Mode::Map { .. } => {}
        }
        let Some(p) = self.presented.clone() else {
            return;
        };
        if self.braille_gate(BrailleGate::Focus) || p.snap.is_sensitive() {
            let id = self.utt_id();
            let built = self.build_focus(p.ctx, &p.snap, id, self.epoch.current(), false);
            let secret = p.snap.is_sensitive()
                || crate::present::node::is_secret(&crate::present::entry_of(&p.snap), &p.snap);
            let (caret, sel) = self.braille_caret_for(p.node);
            self.braille_show_ir_full(
                PresentKind::Focus,
                self.epoch.current(),
                &built.ir,
                p.node,
                self.braille_style_for(&p.snap),
                caret,
                sel,
                false,
                secret,
                fx,
            );
        }
        // The caret line follows the focus IR only for a text-bearing mode whose tracked node
        // is the current focus (SF-9: never overwrite it with a stale or InputHelp line).
        if self.text_active()
            && self
                .text
                .caret
                .tracked()
                .is_some_and(|t| t.node == p.node || t.root == p.node)
        {
            self.braille_text_line_current(fx);
        }
    }

    /// Handle a `BrailleMsg` from the service (state snapshots and notices).
    pub(crate) fn on_braille_msg(&mut self, msg: BrailleMsg, fx: &mut ReaderEffects) {
        match msg {
            BrailleMsg::State(link) => {
                self.braille.link = link.clone();
                if link.is_ready() {
                    // Ready always rebuilds from current Reader state: a late display, a
                    // disable/enable cycle, or focus/review changes while Waiting must show
                    // what is current, not a stale cached frame.
                    self.braille_represent(fx);
                }
            }
            BrailleMsg::Notice(notice) => self.braille_on_notice(notice, fx),
        }
    }

    fn braille_on_notice(&mut self, notice: BrailleNotice, fx: &mut ReaderEffects) {
        if !self.cmd.effective.report.braille {
            return;
        }
        let text = match notice {
            BrailleNotice::DisplayLost => gorca_i18n::t(M::NoticeBrailleLost).to_owned(),
            BrailleNotice::DisplayConnected => gorca_i18n::t(M::NoticeBrailleConnected).to_owned(),
            BrailleNotice::Unavailable => gorca_i18n::t(M::NoticeBrailleUnavailable).to_owned(),
            BrailleNotice::TableFallback {
                requested,
                fallback,
            } => gorca_i18n::msg!(
                NoticeBrailleTableFallback,
                table = requested.as_str(),
                fallback = fallback.as_str()
            ),
        };
        self.braille.notices_spoken = self.braille.notices_spoken.saturating_add(1);
        self.say_queued(&text, fx);
    }

    /// Preview answers (`info.coverage`, boundaries): same redacted IR as speech, only when
    /// braille is already active and never touching its settings or flash gate.
    pub(crate) fn braille_info_ir(&mut self, ir: &Redacted, fx: &mut ReaderEffects) {
        if !self.braille_ready() {
            return;
        }
        let epoch = self.epoch.current();
        self.braille_show_ir_full(
            PresentKind::Info,
            epoch,
            ir,
            ir.node,
            StyleHint::Auto,
            None,
            None,
            false,
            false,
            fx,
        );
    }

    /// Info answers (`info.time_date`, `info.where_am_i`, ...): same words as speech, non-flash.
    pub(crate) fn braille_info_text(&mut self, text: &str, fx: &mut ReaderEffects) {
        if !self.braille_ready() {
            return;
        }
        let epoch = self.epoch.current();
        self.braille_show_text(
            PresentKind::Info,
            epoch,
            text,
            StyleHint::Auto,
            false,
            None,
            None,
            None,
            fx,
        );
    }

    /// Pan/refresh control: silent no-op unless the link is Ready.
    pub(crate) fn braille_control(&mut self, ctl: BrailleControl, fx: &mut ReaderEffects) {
        if !self.braille_ready() {
            return;
        }
        fx.push(ReaderEffect::Braille(BrailleEffect::Ctl(ctl)));
    }

    /// Caret/selection of the tracked text object when it belongs to `node`.
    pub(crate) fn braille_caret_for(&self, node: NodeKey) -> (Option<u32>, Option<(u32, u32)>) {
        let Some(t) = self.text.caret.tracked() else {
            return (None, None);
        };
        if t.node != node && t.root != node {
            return (None, None);
        }
        (t.caret, t.selection())
    }

    /// Style hint for content that normally prefers computer braille: terminals, editable
    /// fields and prompt buffers. `computer_braille = "never"` keeps it Literary.
    fn braille_computer_style(&self) -> StyleHint {
        match self.cmd.effective.braille.computer_braille {
            gorca_braille::ComputerBraille::Never => StyleHint::Literary,
            gorca_braille::ComputerBraille::Always | gorca_braille::ComputerBraille::Auto => {
                StyleHint::Computer
            }
        }
    }

    /// Table style hint for a node: computer braille for terminals and editable fields.
    pub(crate) fn braille_style_for(&self, snap: &gorca_model::NodeSnapshot) -> StyleHint {
        let entry = crate::present::entry_of(snap);
        let role = entry.sem.role;
        if role == gorca_model::sem::SemRole::Terminal
            || entry
                .sem
                .flags
                .contains(gorca_model::sem::SemFlags::EDITABLE)
        {
            self.braille_computer_style()
        } else {
            StyleHint::Auto
        }
    }

    /// Focus presentation (from the redacted IR built by `build_focus`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn braille_focus(
        &mut self,
        ir: &Redacted,
        snap: &Arc<gorca_model::NodeSnapshot>,
        epoch: gorca_model::Epoch,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() || self.epoch.current() != epoch {
            return;
        }
        let secret = snap.is_sensitive()
            || crate::present::node::is_secret(&crate::present::entry_of(snap), snap)
            || ir.ir().flags.contains(gorca_present::IrFlags::SECRET);
        if secret {
            self.braille_show_withheld_impl(
                PresentKind::Focus,
                epoch,
                true,
                BrailleCommitChannel::Focus(snap.key()),
                fx,
            );
            return;
        }
        if !self.braille_gate(BrailleGate::Focus) {
            return;
        }
        let (caret, sel) = self.braille_caret_for(snap.key());
        let style = self.braille_style_for(snap);
        self.braille_show_ir_impl(
            PresentKind::Focus,
            epoch,
            ir,
            snap.key(),
            style,
            caret,
            sel,
            false,
            false,
            true,
            BrailleCommitChannel::Focus(snap.key()),
            fx,
        );
    }

    /// Change presentation of the focused node.
    pub(crate) fn braille_change(
        &mut self,
        ir: &Redacted,
        snap: &gorca_model::NodeSnapshot,
        epoch: gorca_model::Epoch,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() || self.epoch.current() != epoch {
            return;
        }
        let secret = snap.is_sensitive()
            || crate::present::node::is_secret(&crate::present::entry_of(snap), snap)
            || ir.ir().flags.contains(gorca_present::IrFlags::SECRET);
        if secret {
            self.braille_show_withheld_impl(
                PresentKind::Change,
                epoch,
                false,
                BrailleCommitChannel::Other,
                fx,
            );
            return;
        }
        if !self.braille_gate(BrailleGate::Change) {
            return;
        }
        let (caret, sel) = self.braille_caret_for(snap.key());
        let style = self.braille_style_for(snap);
        self.braille_show_ir_full(
            PresentKind::Change,
            epoch,
            ir,
            snap.key(),
            style,
            caret,
            sel,
            false,
            false,
            fx,
        );
    }

    /// Text/caret line presentation (ADR-0009 section 6.2): one region with the current line,
    /// caret and selection, route Linear to the text node with base = line start.
    pub(crate) fn braille_text_line(&mut self, fx: &mut ReaderEffects) {
        self.braille_text_line_at(None, false, fx);
    }

    /// Force the current text line from the newest accepted visual state (Ready re-present).
    fn braille_text_line_current(&mut self, fx: &mut ReaderEffects) {
        let caret = self
            .text
            .caret
            .tracked()
            .and_then(|t| text_effective_caret(t, None));
        self.braille_text_line_at(caret, false, fx);
    }

    /// Text line at an explicit or tracked caret offset. Invalid or out-of-range offsets are
    /// ignored (no fallback to an older caret); secrets fail closed to the withheld presentation.
    pub(crate) fn braille_text_line_at(
        &mut self,
        caret: Option<u32>,
        dedupe: bool,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() {
            return;
        }
        let Some(data) = self.braille_text_data(caret) else {
            return;
        };
        if data.secret {
            let epoch = self.epoch.current();
            self.braille_show_withheld_impl(
                PresentKind::Focus,
                epoch,
                dedupe,
                BrailleCommitChannel::Caret(data.node),
                fx,
            );
            return;
        }
        if !self.braille_gate(BrailleGate::Focus) {
            return;
        }
        if data.text.is_empty() && data.selection.is_none() {
            return;
        }
        let len = gorca_braille::present::scalar_count(&data.text);
        let mut route = RouteMap::new();
        if len > 0 {
            let _ = route.push_linear(0..len, data.node, data.line_start);
        }
        let cursor = Some(Anchor {
            region: 0,
            offset: data.caret_rel.min(len),
        });
        let selection = data.selection.map(|(s, e)| Selection {
            region: 0,
            start: s.min(len),
            end: e.min(len),
        });
        let epoch = self.epoch.current();
        self.braille_show_text_impl(
            PresentKind::Focus,
            epoch,
            &data.text,
            self.braille_computer_style(),
            false,
            Some(route),
            cursor,
            selection,
            dedupe,
            BrailleCommitChannel::Caret(data.node),
            fx,
        );
    }

    fn braille_text_data(&self, caret: Option<u32>) -> Option<TextLineData> {
        let t = self.text.caret.tracked()?;
        let secret = t.kind.secret;
        let caret = match caret {
            Some(off) => {
                if !text_caret_valid(t, off) {
                    return None;
                }
                off
            }
            None => t.caret.unwrap_or(t.win.base()),
        };
        let (text, line_start, caret_rel) = text_line_at(t, caret)?;
        let line_end = line_start.saturating_add(gorca_braille::present::scalar_count(&text));
        let sel = t.selection().and_then(|(a, b)| {
            if b > line_start && a < line_end {
                let s = a.saturating_sub(line_start);
                let e = b.saturating_sub(line_start);
                (e > s).then_some((s, e))
            } else {
                None
            }
        });
        Some(TextLineData {
            text,
            node: t.node,
            line_start,
            caret_rel,
            selection: sel,
            secret,
        })
    }

    /// One shared latest-wins caret visual request (ADR-0009 section 6.6).
    pub(crate) fn braille_text_request(&mut self, caret: Option<u32>, fx: &mut ReaderEffects) {
        if !self.braille_ready() || !self.text_active() {
            return;
        }
        let Some(t) = self.text.caret.tracked() else {
            return;
        };
        let Some(caret) = text_effective_caret(t, caret) else {
            return;
        };
        let node = t.node;
        let secret = t.kind.secret;
        if !secret && !self.braille_gate(BrailleGate::Focus) {
            return;
        }
        let pending = BraillePending::Caret { node, caret };
        self.braille_request_visual(pending, fx);
    }

    /// Lightweight visual-state signature of the tracked text line; lets a stale or duplicate
    /// step avoid replacing the pending latest slot.
    pub(crate) fn braille_text_visual_sig(&self, caret: Option<u32>) -> Option<TextVisualSig> {
        let t = self.text.caret.tracked()?;
        let caret = text_effective_caret(t, caret)?;
        Some(TextVisualSig {
            node: t.node,
            rev: t.win.rev(),
            caret,
            selection: t.selection(),
            secret: t.kind.secret,
        })
    }

    /// Queue an immediate cached-focus visual request (rapid cached hit held by `STORM_HOLD`).
    /// The overlay, gates and IR build happen only when the shared slot renders (leading edge or
    /// at its 2 ms deadline), never once per event in a storm.
    pub(crate) fn braille_request_cached_focus(
        &mut self,
        snap: &Arc<NodeSnapshot>,
        epoch: Epoch,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready()
            || !matches!(self.mode, Mode::Focus)
            || self.epoch.current() != epoch
        {
            return;
        }
        let pending = BraillePending::Focus {
            node: snap.key(),
            epoch,
            snap: Arc::clone(snap),
        };
        self.braille_request_visual(pending, fx);
    }

    /// Shared pending-latest slot with a 2 ms trailing window (ADR-0009 section 6.6).
    fn braille_request_visual(&mut self, pending: BraillePending, fx: &mut ReaderEffects) {
        if !self.braille_ready() {
            return;
        }
        let now = self.now;
        if let Some(last) = self.braille.last_show
            && now.saturating_duration_since(last) < BRAILLE_COALESCE
        {
            let deadline = last + BRAILLE_COALESCE;
            let newly_set = self.braille.pending_deadline != Some(deadline);
            self.braille.pending = Some(pending);
            self.braille.pending_deadline = Some(deadline);
            // Absolute deadline from the last build; a storm replaces pending in place and only
            // the first event of the window arms its timer.
            if newly_set {
                fx.push(ReaderEffect::ArmTimer(deadline));
            }
            return;
        }
        self.braille.pending = None;
        self.braille.pending_deadline = None;
        self.braille_render_visual(pending, fx);
    }

    fn braille_render_visual(&mut self, pending: BraillePending, fx: &mut ReaderEffects) {
        match pending {
            BraillePending::Focus { node, epoch, snap } => {
                if !matches!(self.mode, Mode::Focus) || self.epoch.current() != epoch {
                    return;
                }
                if !matches!(
                    self.focus,
                    crate::focus::FocusState::Settling {
                        candidate,
                        epoch: fe,
                        ..
                    } if candidate == node && fe == epoch
                ) {
                    return;
                }
                let _ = self.braille_render_cached_focus(&snap, epoch, fx);
            }
            BraillePending::Caret { node, caret } => {
                if !self.text_active() {
                    return;
                }
                if self.text.caret.tracked().is_none_or(|t| t.node != node) {
                    return;
                }
                self.braille_text_line_at(Some(caret), true, fx);
            }
        }
    }

    /// Render a cached focus exactly as the settled focus path would, without touching speech
    /// focus state, utterance ids, or timers.
    fn braille_render_cached_focus(
        &mut self,
        snap: &Arc<NodeSnapshot>,
        epoch: Epoch,
        fx: &mut ReaderEffects,
    ) -> bool {
        if !self.braille_ready()
            || !matches!(self.mode, Mode::Focus)
            || self.epoch.current() != epoch
        {
            return false;
        }
        let overlaid = self.spoken_snapshot(snap);
        if self.menu_start_redirect_applies(&overlaid)
            || self.menu_wait_for_mirror_applies(&overlaid)
        {
            return false;
        }
        let secret = overlaid.is_sensitive()
            || crate::present::node::is_secret(&crate::present::entry_of(&overlaid), &overlaid);
        if secret {
            let before = self.braille.shows;
            self.braille_show_withheld_impl(
                PresentKind::Focus,
                epoch,
                true,
                BrailleCommitChannel::Focus(overlaid.key()),
                fx,
            );
            return self.braille.shows > before;
        }
        if !self.braille_gate(BrailleGate::Focus) {
            return false;
        }
        let ctx = if self.selection_node == Some(overlaid.key()) {
            PresentContext::SelectedItem
        } else {
            PresentContext::Focus
        };
        let (ir, silent) = self.compose_focus_ir(ctx, &overlaid, epoch, true);
        let redacted = ir.redacted();
        self.braille.cached_focus = Some(CachedFocus {
            node: overlaid.key(),
            epoch,
            ctx,
            policy: true,
            snap: Arc::clone(&overlaid),
            ir,
            silent,
        });
        if silent {
            return false;
        }
        let before = self.braille.shows;
        self.braille_focus(&redacted, &overlaid, epoch, fx);
        self.braille.shows > before
    }

    /// Fire the braille coalescing timer; early wake-ups re-arm its absolute deadline.
    pub(crate) fn braille_timer(&mut self, now: Instant, fx: &mut ReaderEffects) {
        let Some(deadline) = self.braille.pending_deadline else {
            return;
        };
        let Some(pending) = self.braille.pending.take() else {
            self.braille.pending_deadline = None;
            return;
        };
        if now < deadline {
            self.braille.pending = Some(pending);
            fx.push(ReaderEffect::ArmTimer(deadline));
            return;
        }
        self.braille.pending_deadline = None;
        self.braille_render_visual(pending, fx);
    }

    /// Review line presentation from a `LineModel` (screen/terminal).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn braille_review_model_line(
        &mut self,
        model: &LineModel,
        line: u32,
        cursor: Option<u32>,
        selection: Option<(u32, u32)>,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() {
            return;
        }
        let secret = self.review_line_secret(model, line);
        if secret {
            let epoch = self.epoch.current();
            self.braille_show_withheld(PresentKind::Review, epoch, fx);
            return;
        }
        let text = model
            .lines
            .get(usize::try_from(line).unwrap_or(usize::MAX))
            .map_or("", |l| l.text.as_ref())
            .to_owned();
        let style = if model.source == LineSource::Terminal {
            self.braille_computer_style()
        } else {
            StyleHint::Auto
        };
        self.braille_review_line_text(&text, line, cursor, selection, style, fx);
    }

    /// Review line presentation from already-masked text (document/text models).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn braille_review_line_text(
        &mut self,
        text: &str,
        line: u32,
        cursor: Option<u32>,
        selection: Option<(u32, u32)>,
        style: StyleHint,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() {
            return;
        }
        let len = gorca_braille::present::scalar_count(text);
        let mut route = RouteMap::new();
        if len > 0 {
            let _ = route.push_review_line(0..len, line, 0);
        }
        let cursor = Some(Anchor {
            region: 0,
            offset: cursor.unwrap_or(0).min(len),
        });
        let selection = selection.map(|(s, e)| Selection {
            region: 0,
            start: s.min(len),
            end: e.min(len),
        });
        let epoch = self.epoch.current();
        self.braille_show_text(
            PresentKind::Review,
            epoch,
            text,
            style,
            false,
            Some(route),
            cursor,
            selection,
            fx,
        );
    }

    /// Review object/items presentation (redacted text, no routes).
    pub(crate) fn braille_review_items(
        &mut self,
        items: &[Item],
        secret: bool,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() {
            return;
        }
        if secret {
            let epoch = self.epoch.current();
            self.braille_show_withheld(PresentKind::Review, epoch, fx);
            return;
        }
        let text = items
            .iter()
            .map(Item::text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if text.is_empty() {
            return;
        }
        let epoch = self.epoch.current();
        self.braille_show_text(
            PresentKind::Review,
            epoch,
            &text,
            StyleHint::Auto,
            false,
            None,
            None,
            None,
            fx,
        );
    }

    /// Review presentation of one node as focus would say it (redacted object IR, Fixed/Linear).
    pub(crate) fn braille_review_object_snap(
        &mut self,
        snap: &Arc<gorca_model::NodeSnapshot>,
        k: NodeKey,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() {
            return;
        }
        let secret = snap.is_sensitive()
            || crate::present::node::is_secret(&crate::present::entry_of(snap), snap);
        if secret {
            let epoch = self.epoch.current();
            self.braille_show_withheld(PresentKind::Review, epoch, fx);
            return;
        }
        let id = self.utt_id();
        let built = self.build_focus(
            crate::PresentContext::Focus,
            snap,
            id,
            self.epoch.current(),
            false,
        );
        self.braille_show_ir_full(
            PresentKind::Review,
            self.epoch.current(),
            &built.ir,
            k,
            self.braille_style_for(snap),
            None,
            None,
            false,
            false,
            fx,
        );
    }

    /// Rebuild the current review line for the active cursor (settings change, route).
    pub(crate) fn braille_review_current(&mut self, fx: &mut ReaderEffects) {
        if !self.braille_ready() {
            return;
        }
        let Some(cur) = self.cursor() else {
            return;
        };
        match cur.pos {
            ReviewPos::Screen(Some(p)) => {
                let model = self.review.cur.clone().filter(|m| m.id == p.model);
                if let Some(model) = model {
                    let cursor = Self::flat_cursor_scalar(&model, &p);
                    self.braille_review_model_line(&model, p.line, cursor, None, fx);
                }
            }
            ReviewPos::Document(Some(p)) => {
                let model = self.review.doc.clone().filter(|m| m.model == p.model);
                if let Some(model) = model {
                    let text = model
                        .line_data(p.line)
                        .map_or_else(String::new, |l| l.text.to_string());
                    let cursor = Some(crate::review::document::doc_column_of(&model, &p, p.line));
                    let secret = self.doc_line_secret(model.doc, p.line);
                    if secret {
                        let epoch = self.epoch.current();
                        self.braille_show_withheld(PresentKind::Review, epoch, fx);
                    } else {
                        self.braille_review_line_text(
                            &text,
                            p.line,
                            cursor,
                            None,
                            StyleHint::Auto,
                            fx,
                        );
                    }
                }
            }
            ReviewPos::Object { offset, text_line } => {
                let line_text = text_line.and_then(|line| {
                    let m = self.review.text.as_ref()?;
                    let tl = m.line_at(line)?;
                    Some((
                        line,
                        m.node,
                        tl.text.to_string(),
                        offset.saturating_sub(tl.range.start),
                    ))
                });
                if let Some((line, node, text, cursor)) = line_text {
                    let secret = self.node_secret_or_gone_now(node);
                    if secret {
                        let epoch = self.epoch.current();
                        self.braille_show_withheld(PresentKind::Review, epoch, fx);
                    } else {
                        self.braille_review_line_text(
                            &text,
                            line,
                            Some(cursor),
                            None,
                            self.braille_computer_style(),
                            fx,
                        );
                    }
                    return;
                }
                if let ReviewNode::Node(k) = cur.nav
                    && let gorca_model::Lookup::Hit(v) = self.dir.view(k)
                {
                    let snap = Arc::clone(&v.snap);
                    self.braille_review_object_snap(&snap, k, fx);
                }
            }
            ReviewPos::Screen(None) | ReviewPos::Document(None) => {}
        }
    }

    /// Browse line presentation from the reported items plus the browse cursor and selection.
    pub(crate) fn braille_browse_items(&mut self, items: &[Item], fx: &mut ReaderEffects) {
        if !self.braille_ready() {
            return;
        }
        let Some((doc, _cur, off)) = self.braille_browse_state() else {
            return;
        };
        let Some(h) = self.web.as_ref().and_then(|b| b.docs.get(doc)) else {
            return;
        };
        let secret = self.browse_doc_secret(doc);
        if secret {
            let epoch = self.epoch.current();
            self.braille_show_withheld(PresentKind::Browse, epoch, fx);
            return;
        }
        let (text, line_start) = h.read.with(|d| {
            let start = d.line_range(off).0;
            let end = d.line_range(off).1;
            (crate::speakable::text_in(d, start, end), start)
        });
        let text = text.trim_end_matches('\n').to_owned();
        let mut shown = text;
        if shown.is_empty() {
            shown = items
                .iter()
                .map(Item::text)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
        }
        if shown.is_empty() {
            return;
        }
        let len = gorca_braille::present::scalar_count(&shown);
        let mut route = RouteMap::new();
        if len > 0 {
            let _ = route.push_browse(0..len, doc, line_start);
        }
        let cursor_rel = off.saturating_sub(line_start).min(len);
        let selection = self.browse_selection_in_line(line_start, len);
        let epoch = self.epoch.current();
        self.braille_show_text(
            PresentKind::Browse,
            epoch,
            &shown,
            StyleHint::Auto,
            false,
            Some(route),
            Some(Anchor {
                region: 0,
                offset: cursor_rel,
            }),
            selection,
            fx,
        );
    }

    fn braille_browse_state(&self) -> Option<(DocId, crate::mode::WebCursor, u32)> {
        let b = self.web.as_ref()?;
        let crate::browse::WebMode::Browse { doc, cur, .. } = b.mode else {
            return None;
        };
        Some((doc, cur, b.last_off))
    }

    fn browse_doc_secret(&self, doc: DocId) -> bool {
        let Some(h) = self.web.as_ref().and_then(|b| b.docs.get(doc)) else {
            return true;
        };
        let cur = self.web.as_ref().and_then(|b| {
            if let crate::browse::WebMode::Browse { doc: d, cur, .. } = b.mode
                && d == doc
            {
                Some(cur)
            } else {
                None
            }
        });
        h.read.with(|d| {
            let root_secret = d.root().is_some_and(|r| crate::speakable::secret(d, r));
            let cur_secret = cur.is_some_and(|c| crate::speakable::secret(d, c.node));
            root_secret || cur_secret
        })
    }

    fn browse_selection_in_line(&self, line_start: u32, len: u32) -> Option<Selection> {
        let b = self.web.as_ref()?;
        let (a, c) = b.sel?;
        let (s, e) = (a.min(c), a.max(c));
        let line_end = line_start.saturating_add(len);
        if e <= line_start || s >= line_end {
            return None;
        }
        let rs = s.saturating_sub(line_start).min(len);
        let re = e.saturating_sub(line_start).min(len);
        (re > rs).then_some(Selection {
            region: 0,
            start: rs,
            end: re,
        })
    }

    /// Rebuild the current browse line (settings change or route).
    pub(crate) fn braille_browse_current(&mut self, fx: &mut ReaderEffects) {
        if !self.braille_ready() {
            return;
        }
        let Some((doc, _cur, off)) = self.braille_browse_state() else {
            return;
        };
        let secret = self.browse_doc_secret(doc);
        if secret {
            let epoch = self.epoch.current();
            self.braille_show_withheld(PresentKind::Browse, epoch, fx);
            return;
        }
        let Some(h) = self.web.as_ref().and_then(|b| b.docs.get(doc)) else {
            return;
        };
        let (text, line_start) = h.read.with(|d| {
            let (s, e) = d.line_range(off);
            (crate::speakable::text_in(d, s, e), s)
        });
        let text = text.trim_end_matches('\n').to_owned();
        if text.is_empty() {
            return;
        }
        let len = gorca_braille::present::scalar_count(&text);
        let mut route = RouteMap::new();
        let _ = route.push_browse(0..len, doc, line_start);
        let selection = self.browse_selection_in_line(line_start, len);
        let epoch = self.epoch.current();
        self.braille_show_text(
            PresentKind::Browse,
            epoch,
            &text,
            StyleHint::Auto,
            false,
            Some(route),
            Some(Anchor {
                region: 0,
                offset: off.saturating_sub(line_start).min(len),
            }),
            selection,
            fx,
        );
    }

    /// Chooser presentation from the current item's redacted ListEntry IR.
    pub(crate) fn braille_chooser(
        &mut self,
        ir: &gorca_present::PresIr,
        secret: bool,
        fx: &mut ReaderEffects,
    ) {
        if !self.braille_ready() {
            return;
        }
        if secret {
            let epoch = self.epoch.current();
            self.braille_show_withheld(PresentKind::Chooser, epoch, fx);
            return;
        }
        let redacted = ir.redacted();
        let node = ir.node;
        let epoch = self.epoch.current();
        self.braille_show_ir_full(
            PresentKind::Chooser,
            epoch,
            &redacted,
            node,
            StyleHint::Auto,
            None,
            None,
            false,
            false,
            fx,
        );
    }

    /// Rebuild the chooser presentation (best effort from the open engine).
    pub(crate) fn braille_chooser_represent(&mut self, fx: &mut ReaderEffects) {
        if !self.braille_ready() {
            return;
        }
        let Some(engine) = self.chooser.as_ref() else {
            return;
        };
        if engine.phase() == crate::chooser::ChooserPhase::Closed {
            return;
        }
        let Some(item) = engine.current_item().cloned() else {
            return;
        };
        let position = engine.position();
        let total = engine.total();
        let filter_text = engine.filter_text().to_owned();
        let category_title = engine
            .categories()
            .get(engine.category())
            .map(|c| c.title.clone());
        let source_title = engine.title().clone();
        let multi_category = engine.categories().len() > 1;
        let lang = gorca_i18n::language();
        let show_status = self.cmd.effective.report.chooser_status;
        let chosen = if multi_category && !show_status {
            category_title
                .clone()
                .unwrap_or_else(|| source_title.clone())
        } else {
            source_title.clone()
        };
        let title_text = Some(chosen.rendered(lang));
        let status_text = if show_status {
            if filter_text.is_empty() {
                total.map(|n| {
                    let cat = category_title
                        .as_ref()
                        .map_or_else(|| source_title.rendered(lang), |c| c.rendered(lang));
                    Arc::<str>::from(msg!(ChooserStatusTotal, category = cat.as_ref(), n = n))
                })
            } else {
                total.map(|n| Arc::<str>::from(msg!(ChooserStatusMatches, n = n)))
            }
        } else {
            None
        };
        let presentation = crate::chooser::present_entry(
            &item,
            position,
            self.list_report(),
            &crate::chooser::EntryText {
                title: title_text,
                status: status_text,
            },
            lang,
            self.cmd.effective.browse.description_pause,
        );
        let secret = item.state.secret_stripped;
        self.braille_chooser(&presentation.ir, secret, fx);
    }

    /// Prompt presentation: prompt label + buffer, cursor at the prompt caret, route None.
    pub(crate) fn braille_prompt(&mut self, fx: &mut ReaderEffects) {
        if !self.braille_ready() {
            return;
        }
        let Some(p) = self.prompt.as_ref() else {
            return;
        };
        let (_lang, tag, code) = Self::braille_ui();
        let label = gorca_i18n::t(crate::prompt::prompt_title(p.kind));
        let buf = &p.buf;
        let caret = u32::try_from(p.caret).unwrap_or(u32::MAX);
        let _ = code;
        let regions = vec![
            Region::new(Arc::<str>::from(label))
                .with_lang(tag.clone())
                .with_join(Join::None),
            Region::new(Arc::<str>::from(buf.as_str()))
                .with_lang(tag.clone())
                .with_style(self.braille_computer_style())
                .with_join(Join::Space),
        ];
        let buf_len = gorca_braille::present::scalar_count(buf);
        let epoch = self.epoch.current();
        let mut pres =
            BraillePresentation::new(PresentId(0), epoch, PresentKind::Prompt, tag, regions);
        pres = pres.with_cursor(Anchor {
            region: 1,
            offset: caret.min(buf_len),
        });
        self.braille_commit(pres, fx);
    }

    pub(crate) fn braille_prompt_represent(&mut self, fx: &mut ReaderEffects) {
        self.braille_prompt(fx);
    }

    /// Review line secret check: terminal `secret_lines` flags, mirror-backed node changes and
    /// documents gone/secret fail closed.
    pub(crate) fn review_line_secret(&self, model: &LineModel, line: u32) -> bool {
        if model
            .secret_lines
            .as_ref()
            .and_then(|f| usize::try_from(line).ok().and_then(|i| f.get(i).copied()))
            .unwrap_or(false)
        {
            return true;
        }
        self.line_secret_or_gone_now(model, usize::try_from(line).unwrap_or(usize::MAX))
    }

    /// A document line is secret if any of its zones is a secret node or the document is gone.
    pub(crate) fn doc_line_secret(&self, doc: DocId, line: u32) -> bool {
        let Some(h) = self.web.as_ref().and_then(|b| b.docs.get(doc)) else {
            return true;
        };
        let Some(model) = self.review.doc.as_ref().filter(|m| m.doc == doc) else {
            return true;
        };
        let Some(l) = model.line_data(line) else {
            return false;
        };
        h.read.with(|d| {
            l.zones
                .iter()
                .any(|z| crate::speakable::secret(d, z.target))
        })
    }

    pub(crate) fn flat_cursor_scalar(model: &LineModel, p: &crate::review::FlatPos) -> Option<u32> {
        crate::review::flat::zone_at(model, p.line, p.zone)?;
        Some(crate::review::flat::column_of(model, p))
    }

    /// Handle a routing-key hit (ADR-0009 section 6.4).
    pub(crate) fn on_braille_route_impl(
        &mut self,
        route: gorca_input_api::BrailleRouteEvent,
        fx: &mut ReaderEffects,
    ) {
        let Some(last) = self.braille.last.as_ref() else {
            self.braille.route_stale = self.braille.route_stale.saturating_add(1);
            return;
        };
        if last.id != route.present {
            self.braille.route_stale = self.braille.route_stale.saturating_add(1);
            return;
        }
        if route.hit == CellRoute::None || last.withheld || last.flash {
            self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            return;
        }
        if !self.braille_ready() || !self.cmd.effective.braille.routing_keys {
            self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            return;
        }
        let shown_kind = last.kind;
        let shown_text = last.regions.first().map(|r| Arc::clone(&r.text));
        match self.mode {
            Mode::Focus => match route.hit {
                CellRoute::Review { .. } if shown_kind == PresentKind::Review => {
                    self.route_into_review(route.hit, shown_text.as_deref(), fx);
                }
                CellRoute::Browse { doc, .. } if shown_kind == PresentKind::Browse => {
                    self.route_into_browse(doc, route.hit, fx);
                }
                CellRoute::None
                | CellRoute::Caret { .. }
                | CellRoute::Review { .. }
                | CellRoute::Browse { .. }
                | CellRoute::Fixed { .. } => self.route_focus(route.hit, fx),
            },
            Mode::PassThrough { .. } => self.route_focus(route.hit, fx),
            Mode::Review { .. } => self.route_review(route.hit, fx),
            Mode::Browse { .. } => self.route_browse(route.hit, fx),
            Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::InputHelp { .. }
            | Mode::Map { .. } => {
                self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            }
        }
    }

    fn route_focus(&mut self, hit: CellRoute, fx: &mut ReaderEffects) {
        match hit {
            CellRoute::Caret { node, offset } => {
                let Some(t) = self.text.caret.tracked() else {
                    self.braille.route_denied = self.braille.route_denied.saturating_add(1);
                    return;
                };
                if t.node != node && t.root != node {
                    self.braille.route_denied = self.braille.route_denied.saturating_add(1);
                    return;
                }
                if let Some(t) = self.text.caret.tracked_mut() {
                    t.route_caret(offset);
                }
                // Optimistic re-braille first: the helper sees the moved cursor before app IPC.
                self.braille_text_line(fx);
                self.text.next_req = self.text.next_req.wrapping_add(1);
                let req = crate::text::TextReqId(self.text.next_req);
                fx.push(ReaderEffect::TextFetch {
                    req,
                    op: crate::text::TextOp::SetCaret { node, offset },
                    class: gorca_rt::BudgetClass::Interactive,
                    epoch: self.epoch.current(),
                });
            }
            CellRoute::Review { .. } | CellRoute::Browse { .. } => {
                // A route into a review/browse presentation while in Focus mode: switch cursor
                // only when that source is live; otherwise deny.
                self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            }
            CellRoute::Fixed { node, .. } => {
                if self.node_secret_or_gone_now(node) {
                    self.braille.route_denied = self.braille.route_denied.saturating_add(1);
                    return;
                }
                let focusable = match self.dir.view(node) {
                    gorca_model::Lookup::Hit(v) => {
                        let entry = crate::present::entry_of(&v.snap);
                        v.snap
                            .struct_state()
                            .contains(gorca_model::StructFlags::FOCUSABLE)
                            || entry
                                .sem
                                .flags
                                .contains(gorca_model::sem::SemFlags::FOCUSABLE)
                    }
                    gorca_model::Lookup::Miss | gorca_model::Lookup::Gone => false,
                };
                if !focusable {
                    self.braille.route_denied = self.braille.route_denied.saturating_add(1);
                    return;
                }
                let req = crate::review::NavReqId(self.review.id());
                fx.push(ReaderEffect::ReviewAct {
                    req,
                    act: gorca_connector_api::ActionReq::Focus { node },
                });
            }
            CellRoute::None => {
                self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            }
        }
    }

    /// Focus-mode route on a displayed Review line: switch to Review at the hit and move the
    /// review cursor (ADR-0009 section 6.4).
    fn route_into_review(
        &mut self,
        hit: CellRoute,
        shown_text: Option<&str>,
        fx: &mut ReaderEffects,
    ) {
        use crate::review::ReviewLines;
        let CellRoute::Review { line, offset } = hit else {
            self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            return;
        };
        let screen = self.review.cur.clone().and_then(|model| {
            let z = model.zone_at(line, offset)?;
            let pos = crate::review::flat::pos_at(&model, line, z.zone, z.offset)?;
            let text = model
                .lines
                .get(usize::try_from(line).ok()?)
                .map(|l| l.text.as_ref())?;
            Some((
                text.to_owned(),
                crate::review::ReviewCursor {
                    nav: ReviewNode::from(z.target),
                    pos: ReviewPos::Screen(Some(pos)),
                },
            ))
        });
        let doc = self.review.doc.clone().and_then(|model| {
            let z = model.zone_at(line, offset)?;
            let pos = model.pos_at(line, z.zone, z.offset)?;
            let text = model.line_data(line)?.text.to_string();
            Some((
                text,
                crate::review::ReviewCursor {
                    nav: ReviewNode::from(z.target),
                    pos: ReviewPos::Document(Some(pos)),
                },
            ))
        });
        let chosen = match (screen, doc) {
            (Some(s), Some(d)) => {
                if shown_text == Some(d.0.as_str()) {
                    Some(d.1)
                } else {
                    Some(s.1)
                }
            }
            (Some(s), None) => Some(s.1),
            (None, Some(d)) => Some(d.1),
            (None, None) => None,
        };
        let Some(cursor) = chosen else {
            self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            return;
        };
        let origin_node = self.current_node().map_or(cursor.nav, ReviewNode::Node);
        self.on_mode_epoch(
            ModeMsg::EnterReview {
                origin: crate::review::ReviewOrigin {
                    node: origin_node,
                    from: ReviewFrom::Focus,
                },
                cursor,
            },
            false,
            fx,
        );
        self.route_review(hit, fx);
    }

    /// Focus-mode route on a displayed Browse line: switch to Browse on the active document at
    /// the hit and move the browse cursor (ADR-0009 section 6.4).
    fn route_into_browse(&mut self, doc: DocId, hit: CellRoute, fx: &mut ReaderEffects) {
        let CellRoute::Browse {
            doc: target,
            offset,
        } = hit
        else {
            self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            return;
        };
        if target != doc {
            self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            return;
        }
        let Some((cur, scope, sticky)) = self.web.as_ref().and_then(|b| {
            let active = b.active == Some(doc)
                || matches!(
                    b.mode,
                    crate::browse::WebMode::Browse { doc: d, .. }
                        | crate::browse::WebMode::Focus { doc: d, .. }
                        if d == doc
                );
            if !active {
                return None;
            }
            let h = b.docs.get(doc)?;
            let cur = h
                .read
                .with(|d| crate::browse::cursor::cursor_at(d, offset))?;
            let (scope, sticky) = match b.mode {
                crate::browse::WebMode::Browse { scope, sticky, .. } => (scope, sticky),
                crate::browse::WebMode::Focus { scope, .. } => (scope, false),
                crate::browse::WebMode::Inactive | crate::browse::WebMode::Loading { .. } => {
                    (crate::browse::Scope::Document, false)
                }
            };
            Some((cur, scope, sticky))
        }) else {
            self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            return;
        };
        if let Some(b) = self.web.as_mut() {
            b.mode = crate::browse::WebMode::Browse {
                doc,
                cur,
                scope,
                sticky,
            };
        }
        self.on_mode_epoch(ModeMsg::EnterBrowse { doc }, false, fx);
        self.route_browse(hit, fx);
    }

    fn route_review(&mut self, hit: CellRoute, fx: &mut ReaderEffects) {
        match hit {
            CellRoute::Review { line, offset } => {
                let Some(cur) = self.cursor() else {
                    self.braille.route_denied = self.braille.route_denied.saturating_add(1);
                    return;
                };
                if cur.nav.is_doc()
                    && let Some(model) = self.review.doc.clone()
                {
                    let Some(z) = model.zone_at(line, offset) else {
                        self.braille.route_denied = self.braille.route_denied.saturating_add(1);
                        return;
                    };
                    let Some(pos) = model.pos_at(line, z.zone, z.offset) else {
                        self.braille.route_denied = self.braille.route_denied.saturating_add(1);
                        return;
                    };
                    let nav = ReviewNode::from(z.target);
                    self.set_cursor(crate::review::ReviewCursor {
                        nav,
                        pos: ReviewPos::Document(Some(pos)),
                    });
                    self.braille_review_current(fx);
                    return;
                }
                let Some(model) = self.review.cur.clone() else {
                    self.braille.route_denied = self.braille.route_denied.saturating_add(1);
                    return;
                };
                let Some(z) = model.zone_at(line, offset) else {
                    self.braille.route_denied = self.braille.route_denied.saturating_add(1);
                    return;
                };
                let Some(pos) = crate::review::flat::pos_at(&model, line, z.zone, z.offset) else {
                    self.braille.route_denied = self.braille.route_denied.saturating_add(1);
                    return;
                };
                let nav = ReviewNode::from(z.target);
                self.set_cursor(crate::review::ReviewCursor {
                    nav,
                    pos: ReviewPos::Screen(Some(pos)),
                });
                self.braille_review_current(fx);
            }
            CellRoute::Fixed { node, offset } | CellRoute::Caret { node, offset } => {
                self.set_cursor(crate::review::ReviewCursor {
                    nav: ReviewNode::Node(node),
                    pos: ReviewPos::Object {
                        offset,
                        text_line: None,
                    },
                });
                self.braille_review_current(fx);
            }
            CellRoute::Browse { doc, offset } => self.browse_route_offset(doc, offset, fx),
            CellRoute::None => {
                self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            }
        }
    }

    fn route_browse(&mut self, hit: CellRoute, fx: &mut ReaderEffects) {
        match hit {
            CellRoute::Browse { doc, offset } => self.browse_route_offset(doc, offset, fx),
            // In browse mode a Caret hit moves the virtual cursor only, never the app caret.
            CellRoute::Caret { node, offset } => {
                if let Some((doc, dnode)) = self.web.as_ref().and_then(|b| b.join.get(node)) {
                    let target = self
                        .web
                        .as_ref()
                        .and_then(|b| b.docs.get(doc))
                        .and_then(|h| h.read.with(|d| d.offset_of(dnode)))
                        .map_or(offset, |base| base.saturating_add(offset));
                    self.browse_route_offset(doc, target, fx);
                } else {
                    self.braille.route_denied = self.braille.route_denied.saturating_add(1);
                }
            }
            CellRoute::Review { .. } | CellRoute::Fixed { .. } | CellRoute::None => {
                self.braille.route_denied = self.braille.route_denied.saturating_add(1);
            }
        }
    }
}

/// Visual fingerprint of the tracked text line: a step that leaves it unchanged (a stale reply
/// or timer, a repeated caret report) must not replace the pending latest slot.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct TextVisualSig {
    node: NodeKey,
    rev: u64,
    caret: u32,
    selection: Option<(u32, u32)>,
    secret: bool,
}

/// Two presentations show the same visual state when everything but their PresentId matches
/// (epoch included: a newer epoch is a visual change per ADR-0009 section 6.6).
fn same_visual(a: &BraillePresentation, b: &BraillePresentation) -> bool {
    a.epoch == b.epoch
        && a.kind == b.kind
        && a.regions == b.regions
        && a.cursor == b.cursor
        && a.selection == b.selection
        && a.withheld == b.withheld
        && a.flash == b.flash
        && a.ui_lang == b.ui_lang
}

/// An offset is valid against the current tracked line when it is inside the known text length
/// and either in the window or covered by a cached toolkit line; out-of-range offsets are ignored.
fn text_caret_valid(t: &crate::text::caret::Tracked, off: u32) -> bool {
    if t.win.len().is_some_and(|len| off > len) {
        return false;
    }
    if off >= t.win.base() && off <= t.win.end() {
        return true;
    }
    t.win.line_at(off).is_some()
}

/// Newest accepted visual caret: an explicit incoming offset (or `None` when invalid), else a
/// pending held offset rendered early, else the tracked caret.
fn text_effective_caret(t: &crate::text::caret::Tracked, caret: Option<u32>) -> Option<u32> {
    if let Some(off) = caret {
        text_caret_valid(t, off).then_some(off)
    } else {
        let held = t.held_offset().filter(|off| text_caret_valid(t, *off));
        Some(held.or(t.caret).unwrap_or_else(|| t.win.base()))
    }
}

/// Extracted caret-line text data.
struct TextLineData {
    text: String,
    node: NodeKey,
    line_start: u32,
    caret_rel: u32,
    selection: Option<(u32, u32)>,
    secret: bool,
}

/// Current line text, its flat scalar start and the caret offset relative to the line.
fn text_line_at(t: &crate::text::caret::Tracked, caret: u32) -> Option<(String, u32, u32)> {
    let win = &t.win;
    let chars = win.chars();
    if chars.is_empty() {
        let line = win.line_at(caret)?;
        let rel = caret.saturating_sub(line.range.start);
        return Some((line.text.to_string(), line.range.start, rel));
    }
    let base = win.base();
    let end = win.end();
    if caret < base || caret > end {
        let line = win.line_at(caret)?;
        let rel = caret.saturating_sub(line.range.start);
        return Some((line.text.to_string(), line.range.start, rel));
    }
    let rel = usize::try_from(caret.saturating_sub(base)).unwrap_or(usize::MAX);
    let len = chars.len();
    let before = &chars[..rel.min(len)];
    let start = before
        .iter()
        .rposition(|c| *c == '\n')
        .map_or(0, |i| i.saturating_add(1));
    let after = rel.min(len);
    let stop = chars[after..]
        .iter()
        .position(|c| *c == '\n')
        .map_or(len, |i| after.saturating_add(i));
    let text: String = chars.get(start..stop).unwrap_or_default().iter().collect();
    let line_start = base.saturating_add(u32::try_from(start).unwrap_or(u32::MAX));
    let caret_rel = caret.saturating_sub(line_start);
    Some((text, line_start, caret_rel))
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::wildcard_enum_match_arm
    )]

    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use gorca_input_api::{KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind};
    use gorca_mirror::{ApplyOrigin, MirrorWriter, mirror};
    use gorca_model::{
        AppId, ConnectorId, Epoch, Freshness, LocalId, NodeSnapshot, PropMask, Role, SnapshotBatch,
        StateSet, TextWindowFill,
    };
    use gorca_output_api::{BrailleConfig, BrailleLink, BrailleNotice, BrailleOut, ReadyInfo};
    use gorca_rt::EpochCell;

    use super::*;
    use crate::directory::MirrorDirectory;
    use crate::mode::ModeKeys;
    use crate::reader::{Reader, ReaderEffect, ReaderEffects, ReaderMsg};
    use crate::text::TextMsg;
    use crate::text::caret::Reply;

    fn app() -> AppId {
        AppId {
            connector: ConnectorId(1),
            serial: 1,
        }
    }

    fn key(n: u64) -> NodeKey {
        NodeKey {
            app: app(),
            local: LocalId(n),
        }
    }

    fn snap(n: u64, role: Role, name: &str, states: StateSet) -> Arc<NodeSnapshot> {
        Arc::new(
            NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
                .with_name(Some(Arc::from(name)))
                .with_have(
                    PropMask::PRESENT | PropMask::ATTRS | PropMask::PARENT | PropMask::STATES,
                )
                .with_test_source(role, states),
        )
    }

    #[derive(Default)]
    struct RecordingOut {
        link: Mutex<Option<BrailleLink>>,
        shown: Mutex<Vec<Arc<BraillePresentation>>>,
        configs: Mutex<Vec<Arc<BrailleConfig>>>,
        controls: Mutex<Vec<BrailleControl>>,
    }

    impl RecordingOut {
        fn ready() -> Arc<Self> {
            let out = RecordingOut::default();
            *out.link.lock().unwrap() = Some(BrailleLink::Ready(Arc::new(ReadyInfo::new(
                40, 1, 8, "vr", "Virtual",
            ))));
            Arc::new(out)
        }

        fn set_link(&self, link: BrailleLink) {
            *self.link.lock().unwrap() = Some(link);
        }

        fn shown(&self) -> Vec<Arc<BraillePresentation>> {
            self.shown.lock().unwrap().clone()
        }

        fn last(&self) -> Arc<BraillePresentation> {
            self.shown.lock().unwrap().last().cloned().unwrap()
        }
    }

    impl BrailleOut for RecordingOut {
        fn show(&self, presentation: Arc<BraillePresentation>) {
            self.shown.lock().unwrap().push(presentation);
        }
        fn configure(&self, config: Arc<BrailleConfig>) {
            self.configs.lock().unwrap().push(config);
        }
        fn control(&self, cmd: BrailleControl) {
            self.controls.lock().unwrap().push(cmd);
        }
        fn link(&self) -> BrailleLink {
            self.link
                .lock()
                .unwrap()
                .clone()
                .unwrap_or(BrailleLink::Waiting)
        }
    }

    struct Fx {
        reader: Reader,
        writer: MirrorWriter,
        epoch: Arc<EpochCell>,
        now: Instant,
        out: Arc<RecordingOut>,
    }

    fn fixture() -> Fx {
        let epoch = Arc::new(EpochCell::new());
        let dir = Arc::new(MirrorDirectory::new());
        let (writer, handle) = mirror();
        dir.insert(app(), &handle);
        let out = RecordingOut::ready();
        let reader =
            Reader::new(Arc::clone(&epoch), dir, ModeKeys::default()).with_braille_out(out.clone());
        Fx {
            reader,
            writer,
            epoch,
            now: Instant::now(),
            out,
        }
    }

    impl Fx {
        fn pump(&self, fx: &ReaderEffects) {
            for e in fx {
                if let ReaderEffect::Braille(b) = e {
                    match b {
                        BrailleEffect::Show(p) => self.out.show(Arc::clone(p)),
                        BrailleEffect::Configure(c) => self.out.configure(Arc::clone(c)),
                        BrailleEffect::Ctl(c) => self.out.control(*c),
                    }
                }
            }
        }

        fn settings(&mut self, edit: impl FnOnce(&mut gorca_config::Settings)) {
            edit(Arc::make_mut(&mut self.reader.cmd.effective));
        }

        fn load(&mut self, nodes: Vec<Arc<NodeSnapshot>>) {
            self.writer.apply(
                SnapshotBatch {
                    nodes,
                    ..Default::default()
                },
                ApplyOrigin::Push,
            );
        }

        fn focus(&mut self, n: u64) -> ReaderEffects {
            let fx = self.reader.handle(
                ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(n) }),
                self.now,
            );
            self.pump(&fx);
            self.now += Duration::from_millis(60);
            let timer = self.reader.handle(ReaderMsg::Timer, self.now);
            self.pump(&timer);
            fx
        }

        fn handle(&mut self, msg: ReaderMsg) -> ReaderEffects {
            let fx = self.reader.handle(msg, self.now);
            self.pump(&fx);
            fx
        }

        fn handle_at(&mut self, msg: ReaderMsg, at: Instant) -> ReaderEffects {
            self.now = at;
            self.handle(msg)
        }

        fn focus_at(&mut self, n: u64, at: Instant) -> ReaderEffects {
            self.handle_at(
                ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(n) }),
                at,
            )
        }

        fn state(&mut self, link: BrailleLink) -> ReaderEffects {
            self.out.set_link(link.clone());
            let fx = self
                .reader
                .handle(ReaderMsg::Braille(BrailleMsg::State(link)), self.now);
            self.pump(&fx);
            fx
        }

        fn route(&mut self, id: PresentId, hit: CellRoute) -> ReaderEffects {
            let epoch = self.epoch.advance();
            let fx = self.reader.handle(
                ReaderMsg::Key(KeyIntent {
                    event: KeyEvent {
                        keycode: 0,
                        keysym: 0,
                        unichar: 0,
                        modifiers: Modifiers::empty(),
                        pressed: true,
                    },
                    kind: PressKind::Press,
                    class: KeyClass::BrailleRoute(gorca_input_api::BrailleRouteEvent {
                        present: id,
                        hit,
                        at: self.now,
                    }),
                    repeat: 1,
                    chord: None,
                    epoch: Epoch(epoch.0),
                    at: self.now,
                }),
                self.now,
            );
            self.pump(&fx);
            fx
        }

        fn track_text(&mut self, n: u64, text: &str, caret: u32) -> ReaderEffects {
            let s = snap(
                n,
                Role::TextEntry,
                "field",
                StateSet::EDITABLE | StateSet::FOCUSED,
            );
            let mut fx = ReaderEffects::new();
            self.reader.now = self.now;
            self.reader.text_track(&s, &mut fx);
            let (req, _) = fx
                .iter()
                .find_map(|e| match e {
                    ReaderEffect::TextFetch { req, op, .. } => Some((*req, *op)),
                    _ => None,
                })
                .expect("prefetch");
            let len = u32::try_from(text.chars().count()).unwrap_or(0);
            let reply = Reply::Window(TextWindowFill {
                base: 0,
                text: Arc::from(text),
                len,
                caret: Some(caret),
            });
            let fx = self.reader.handle(
                ReaderMsg::Text(TextMsg::Fetched {
                    req,
                    epoch: self.epoch.current(),
                    result: Ok(reply),
                }),
                self.now,
            );
            self.pump(&fx);
            fx
        }
    }

    fn braille_shows(fx: &ReaderEffects) -> Vec<Arc<BraillePresentation>> {
        fx.iter()
            .filter_map(|e| match e {
                ReaderEffect::Braille(BrailleEffect::Show(p)) => Some(Arc::clone(p)),
                _ => None,
            })
            .collect()
    }

    fn spoken_texts(fx: &ReaderEffects) -> Vec<String> {
        fx.iter()
            .filter_map(|e| match e {
                ReaderEffect::Speak(s) => Some(
                    s.utterance
                        .segments
                        .iter()
                        .map(|g| g.text.to_string())
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
                _ => None,
            })
            .collect()
    }

    fn add_timers(fx: &ReaderEffects, timers: &mut std::collections::BTreeSet<Instant>) {
        for e in fx {
            if let ReaderEffect::ArmTimer(at) = e {
                timers.insert(*at);
            }
        }
    }

    #[test]
    fn focus_shows_regions_and_link_transitions_re_emit_last() {
        let mut f = fixture();
        f.load(vec![snap(1, Role::Button, "Save", StateSet::FOCUSABLE)]);
        let fx = f.focus(1);
        let direct = braille_shows(&fx);
        let shown = f.out.shown();
        assert!(!shown.is_empty(), "focus must produce braille: {fx:?}");
        let first = &shown[0];
        assert_eq!(first.kind, PresentKind::Focus);
        assert!(!first.withheld);
        assert!(
            first.regions.iter().any(|r| r.text.contains("Save")),
            "name must be brailled: {first:?}"
        );
        assert_eq!(first.id, PresentId(1));
        assert_eq!(direct.last().map(|p| p.id), Some(first.id));

        let lost = f.state(BrailleLink::Lost);
        assert!(braille_shows(&lost).is_empty());
        let info = Arc::new(ReadyInfo::new(40, 1, 8, "vr", "Virtual"));
        let ready = f.state(BrailleLink::Ready(info));
        let re = braille_shows(&ready);
        assert_eq!(re.len(), 1);
        assert_eq!(re[0].kind, PresentKind::Focus);
        assert_ne!(re[0].id, first.id);
        assert_eq!(re[0].regions[0].text, first.regions[0].text);
        let again = f.state(BrailleLink::Ready(Arc::new(ReadyInfo::new(
            40, 1, 8, "vr", "Virtual",
        ))));
        // Every Ready notification rebuilds current state; the service only sends transitions,
        // so a repeat is harmless and guarantees recovery after a dropped Lost state.
        let repeat = braille_shows(&again);
        assert_eq!(repeat.len(), 1);
        assert_eq!(repeat[0].kind, PresentKind::Focus);
        assert_eq!(repeat[0].regions[0].text, first.regions[0].text);
        assert_eq!(f.out.shown().len(), 3);
    }

    #[test]
    fn focus_is_skipped_when_link_is_not_ready_and_withheld_when_secret() {
        let mut f = fixture();
        f.state(BrailleLink::Waiting);
        f.load(vec![snap(1, Role::Button, "Save", StateSet::FOCUSABLE)]);
        f.focus(1);
        assert!(f.out.shown().is_empty(), "no frames before Ready");

        let mut f = fixture();
        f.state(BrailleLink::Ready(Arc::new(ReadyInfo::new(
            40, 1, 8, "vr", "Virtual",
        ))));
        f.load(vec![Arc::new(
            (*snap(2, Role::TextEntry, "hunter2", StateSet::FOCUSABLE))
                .clone()
                .force_secret(),
        )]);
        f.focus(2);
        let p = f.out.last();
        assert!(p.withheld);
        assert_eq!(p.kind, PresentKind::Focus);
        assert_eq!(p.regions.len(), 1);
        assert_eq!(
            p.regions[0].text.as_ref(),
            hidden_marker(gorca_i18n::language().code())
        );
        assert!(p.cursor.is_none() && p.selection.is_none());
        assert!(p.regions[0].route.spans().is_empty());
        assert!(!p.regions[0].text.contains("hunter2"));
    }

    #[test]
    fn focus_gate_and_settings_configure() {
        let mut f = fixture();
        f.settings(|s| s.braille.focus = false);
        f.load(vec![snap(1, Role::Button, "Save", StateSet::FOCUSABLE)]);
        f.focus(1);
        assert!(f.out.shown().is_empty(), "focus gate off");

        let mut fx = ReaderEffects::new();
        f.reader.braille_on_settings(&mut fx);
        f.pump(&fx);
        assert_eq!(f.out.configs.lock().unwrap().len(), 1);
        assert!(braille_shows(&fx).is_empty());

        f.settings(|s| s.braille.enabled = false);
        let mut fx = ReaderEffects::new();
        f.reader.braille_on_settings(&mut fx);
        f.pump(&fx);
        assert_eq!(f.out.configs.lock().unwrap().len(), 2);
        assert!(f.reader.braille.last.is_none());
    }

    #[test]
    fn text_line_caret_selection_and_routing() {
        let mut f = fixture();
        let fx = f.track_text(7, "hello\nworld", 1);
        let show = braille_shows(&fx);
        assert_eq!(show.len(), 1, "text line brailled: {fx:?}");
        let first = show[0].clone();
        assert_eq!(first.kind, PresentKind::Focus);
        assert_eq!(first.regions[0].text.as_ref(), "hello");
        assert_eq!(
            first.cursor,
            Some(Anchor {
                region: 0,
                offset: 1
            })
        );
        assert_eq!(first.regions[0].route.spans().len(), 1);
        let span = &first.regions[0].route.spans()[0];
        match &span.dest {
            gorca_braille::RouteDest::Linear { node } => {
                assert_eq!(*node, key(7));
                assert_eq!(span.base, 0);
            }
            other => panic!("expected Linear route: {other:?}"),
        }

        let fx = f.route(
            first.id,
            CellRoute::Caret {
                node: key(7),
                offset: 7,
            },
        );
        let show = braille_shows(&fx);
        assert_eq!(show.len(), 1, "optimistic caret re-braille: {fx:?}");
        let second = show[0].clone();
        assert_eq!(second.id, PresentId(first.id.0 + 1));
        assert_ne!(second.id, first.id);
        assert_eq!(second.regions[0].text.as_ref(), "world");
        assert_eq!(
            second.cursor,
            Some(Anchor {
                region: 0,
                offset: 1
            })
        );
        let span = &second.regions[0].route.spans()[0];
        match &span.dest {
            gorca_braille::RouteDest::Linear { node } => {
                assert_eq!(*node, key(7));
                assert_eq!(span.base, 6);
            }
            other => panic!("expected Linear route: {other:?}"),
        }
        let fetch = fx
            .iter()
            .find_map(|e| match e {
                ReaderEffect::TextFetch {
                    op: crate::text::TextOp::SetCaret { node, offset },
                    ..
                } => Some((*node, *offset)),
                _ => None,
            })
            .expect("SetCaret fetch");
        assert_eq!(fetch, (key(7), 7));
        let order = fx
            .iter()
            .position(|e| matches!(e, ReaderEffect::Braille(BrailleEffect::Show(_))))
            .unwrap();
        let ipc = fx
            .iter()
            .position(|e| matches!(e, ReaderEffect::TextFetch { .. }))
            .unwrap();
        assert!(order < ipc, "optimistic braille must precede app IPC");

        let stale = f.route(
            first.id,
            CellRoute::Caret {
                node: key(7),
                offset: 2,
            },
        );
        assert!(braille_shows(&stale).is_empty());
        assert_eq!(f.reader.braille.route_stale, 1);

        f.settings(|s| s.braille.routing_keys = false);
        let denied = f.route(
            second.id,
            CellRoute::Caret {
                node: key(7),
                offset: 2,
            },
        );
        assert!(braille_shows(&denied).is_empty());
        assert_eq!(f.reader.braille.route_denied, 1);

        f.settings(|s| s.braille.routing_keys = true);
        let none = f.route(second.id, CellRoute::None);
        assert!(braille_shows(&none).is_empty());
        assert_eq!(f.reader.braille.route_denied, 2);
    }

    #[test]
    fn fixed_focus_route_focuses_focusable_node_and_secret_withheld() {
        let mut f = fixture();
        f.load(vec![
            snap(1, Role::Button, "One", StateSet::FOCUSABLE),
            snap(2, Role::Button, "Two", StateSet::FOCUSABLE),
            snap(3, Role::Label, "Plain", StateSet::empty()),
        ]);
        f.focus(1);
        let id = f.out.last().id;
        let fx = f.route(
            id,
            CellRoute::Fixed {
                node: key(2),
                offset: 0,
            },
        );
        let act = fx.iter().find_map(|e| match e {
            ReaderEffect::ReviewAct {
                act: gorca_connector_api::ActionReq::Focus { node },
                ..
            } => Some(*node),
            _ => None,
        });
        assert_eq!(
            act,
            Some(key(2)),
            "focusable fixed target requests focus: {fx:?}"
        );
        let denied = f.route(
            id,
            CellRoute::Fixed {
                node: key(3),
                offset: 0,
            },
        );
        assert!(
            !denied
                .iter()
                .any(|e| matches!(e, ReaderEffect::ReviewAct { .. }))
        );
        assert_eq!(f.reader.braille.route_denied, 1);

        let mut g = fixture();
        g.load(vec![Arc::new(
            (*snap(4, Role::TextEntry, "secret", StateSet::FOCUSABLE))
                .clone()
                .force_secret(),
        )]);
        g.focus(4);
        let withheld = g.out.last();
        assert!(withheld.withheld);
        let fx = g.route(
            withheld.id,
            CellRoute::Fixed {
                node: key(4),
                offset: 0,
            },
        );
        assert!(braille_shows(&fx).is_empty());
        assert_eq!(g.reader.braille.route_denied, 1);
    }

    #[test]
    fn prompt_has_label_and_buffer_regions_cursor_and_denies_routes() {
        let mut f = fixture();
        let mut fx = ReaderEffects::new();
        f.reader
            .open_prompt_kind(crate::mode::PromptKind::Find, &mut fx);
        f.pump(&fx);
        let p = f.out.last();
        assert_eq!(p.kind, PresentKind::Prompt);
        assert_eq!(p.regions.len(), 2);
        assert!(!p.regions[0].text.is_empty());
        assert_eq!(p.regions[1].text.as_ref(), "");
        assert_eq!(
            p.cursor,
            Some(Anchor {
                region: 1,
                offset: 0
            })
        );
        assert!(p.regions.iter().all(|r| r.route.spans().is_empty()));

        if let Some(prompt) = f.reader.prompt.as_mut() {
            prompt.buf = "abc".to_owned();
            prompt.caret = 2;
        }
        let mut fx = ReaderEffects::new();
        f.reader.braille_prompt(&mut fx);
        f.pump(&fx);
        let p = f.out.last();
        assert_eq!(p.regions[1].text.as_ref(), "abc");
        assert_eq!(
            p.cursor,
            Some(Anchor {
                region: 1,
                offset: 2
            })
        );
        let fx = f.route(
            p.id,
            CellRoute::Caret {
                node: key(1),
                offset: 1,
            },
        );
        assert!(braille_shows(&fx).is_empty());
        assert_eq!(f.reader.braille.route_denied, 1);
    }

    #[test]
    fn chooser_renders_redacted_entry_and_withholds_secret_items() {
        use crate::chooser::{ChooserItem, EntryText, ItemKey, ListReport, present_entry};
        let mut f = fixture();
        let item = ChooserItem::new("Alpha", ItemKey::Opaque(1)).with_detail("Detail");
        let p = present_entry(
            &item,
            (Some(1), Some(2)),
            ListReport::default(),
            &EntryText {
                title: Some(Arc::from("Commands")),
                status: None,
            },
            gorca_i18n::language(),
            false,
        );
        let mut fx = ReaderEffects::new();
        f.reader.braille_chooser(&p.ir, false, &mut fx);
        f.pump(&fx);
        let shown = f.out.last();
        assert_eq!(shown.kind, PresentKind::Chooser);
        assert!(!shown.withheld);
        let text: String = shown
            .regions
            .iter()
            .map(|r| r.text.as_ref())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("Alpha"), "{text}");
        assert!(text.contains("Commands"), "{text}");
        assert!(shown.regions.iter().all(|r| r.route.spans().is_empty()));

        let mut secret = item.clone();
        secret.state.secret_stripped = true;
        let p = present_entry(
            &secret,
            (Some(1), Some(1)),
            ListReport::default(),
            &EntryText::default(),
            gorca_i18n::language(),
            false,
        );
        let mut fx = ReaderEffects::new();
        f.reader.braille_chooser(&p.ir, true, &mut fx);
        f.pump(&fx);
        let shown = f.out.last();
        assert!(shown.withheld);
        assert_eq!(shown.regions.len(), 1);
        assert!(!shown.regions[0].text.contains("Alpha"));
    }

    #[test]
    fn review_line_text_and_object_builders_and_secret() {
        let mut f = fixture();
        let mut fx = ReaderEffects::new();
        f.reader.braille_review_line_text(
            "hello",
            2,
            Some(3),
            Some((0, 2)),
            StyleHint::Computer,
            &mut fx,
        );
        f.pump(&fx);
        let p = f.out.last();
        assert_eq!(p.kind, PresentKind::Review);
        assert_eq!(p.regions[0].text.as_ref(), "hello");
        assert_eq!(
            p.cursor,
            Some(Anchor {
                region: 0,
                offset: 3
            })
        );
        assert_eq!(
            p.selection,
            Some(Selection {
                region: 0,
                start: 0,
                end: 2
            })
        );
        let span = &p.regions[0].route.spans()[0];
        assert_eq!(span.dest, gorca_braille::RouteDest::ReviewLine { line: 2 });

        let snap = snap(5, Role::Button, "Apply", StateSet::FOCUSABLE);
        let mut fx = ReaderEffects::new();
        f.reader.braille_review_object_snap(&snap, key(5), &mut fx);
        f.pump(&fx);
        let p = f.out.last();
        assert_eq!(p.kind, PresentKind::Review);
        assert!(p.regions.iter().any(|r| r.text.contains("Apply")), "{p:?}");

        let secret = Arc::new((*snap).clone().force_secret());
        let mut fx = ReaderEffects::new();
        f.reader
            .braille_review_object_snap(&secret, key(5), &mut fx);
        f.pump(&fx);
        let p = f.out.last();
        assert!(p.withheld);
        assert!(!p.regions[0].text.contains("Apply"));
        assert!(p.cursor.is_none());
    }

    #[test]
    fn notices_are_flash_and_respect_report_braille() {
        let mut f = fixture();
        let fx = f.handle(ReaderMsg::Braille(BrailleMsg::Notice(
            BrailleNotice::DisplayLost,
        )));
        let show = braille_shows(&fx);
        assert_eq!(show.len(), 1, "notice brailled: {fx:?}");
        assert_eq!(show[0].kind, PresentKind::Notice);
        assert!(show[0].flash);
        assert!(!show[0].regions.is_empty());
        assert!(fx.iter().any(|e| matches!(e, ReaderEffect::Speak(_))));
        assert_eq!(f.reader.braille.notices_spoken, 1);

        f.settings(|s| s.report.braille = false);
        let before = f.out.shown().len();
        let fx = f.handle(ReaderMsg::Braille(BrailleMsg::Notice(
            BrailleNotice::DisplayConnected,
        )));
        assert!(fx.iter().all(|e| !matches!(e, ReaderEffect::Speak(_))));
        assert!(braille_shows(&fx).is_empty());
        assert_eq!(f.out.shown().len(), before);
    }

    #[test]
    fn a_secret_announcement_is_withheld_on_braille_without_speech() {
        let mut f = fixture();
        f.load(vec![snap(
            2,
            Role::PasswordEntry,
            "Password",
            StateSet::empty(),
        )]);
        let fx = f.handle(ReaderMsg::Background(
            crate::reader::BackgroundMsg::Announcement {
                app: app(),
                node: Some(key(2)),
                text: Arc::from("SUPERSECRET-PW"),
                politeness: gorca_model::Politeness::Assertive,
                withheld: false,
            },
        ));
        assert!(fx.iter().all(|e| !matches!(e, ReaderEffect::Speak(_))));
        let p = f.out.last();
        assert!(p.withheld, "secret announcement shown as withheld: {p:?}");
        assert_eq!(p.kind, PresentKind::Notice);
        assert_eq!(
            p.regions[0].text.as_ref(),
            hidden_marker(gorca_i18n::language().code())
        );
        assert!(!p.regions[0].text.contains("SUPERSECRET-PW"));
    }

    #[test]
    fn info_text_is_non_flash_and_controls_require_ready() {
        let mut f = fixture();
        let mut fx = ReaderEffects::new();
        f.reader.braille_info_text("info words", &mut fx);
        let show = braille_shows(&fx);
        assert_eq!(show.len(), 1);
        assert_eq!(show[0].kind, PresentKind::Info);
        assert!(!show[0].flash);
        assert_eq!(show[0].regions[0].text.as_ref(), "info words");

        f.state(BrailleLink::Lost);
        let mut fx = ReaderEffects::new();
        f.reader.braille_control(BrailleControl::Refresh, &mut fx);
        f.reader.braille_info_text("ignored", &mut fx);
        f.pump(&fx);
        assert!(braille_shows(&fx).is_empty());
        assert_eq!(f.out.controls.lock().unwrap().len(), 0);
    }

    #[test]
    fn late_ready_and_reconnect_represent_current_state_not_stale_last() {
        let mut f = fixture();
        f.out.set_link(BrailleLink::Waiting);
        f.load(vec![
            snap(1, Role::Button, "Save", StateSet::FOCUSABLE),
            snap(2, Role::Button, "Later", StateSet::FOCUSABLE),
        ]);
        f.focus(1);
        assert!(f.out.shown().is_empty(), "no frame while Waiting");

        let info = || BrailleLink::Ready(Arc::new(ReadyInfo::new(40, 1, 8, "vr", "Virtual")));
        let fx = f.state(info());
        let shown = braille_shows(&fx);
        assert_eq!(
            shown.len(),
            1,
            "Ready without last must present current focus"
        );
        assert_eq!(shown[0].kind, PresentKind::Focus);
        assert!(shown[0].regions.iter().any(|r| r.text.contains("Save")));

        // Focus moves while the display is lost; Ready must show Later, not cached Save.
        f.state(BrailleLink::Waiting);
        f.focus(2);
        let fx = f.state(info());
        let shown = braille_shows(&fx);
        assert_eq!(shown.len(), 1, "reconnect presents current state");
        assert!(shown[0].regions.iter().any(|r| r.text.contains("Later")));
        assert!(shown[0].regions.iter().all(|r| !r.text.contains("Save")));
    }

    #[test]
    fn disable_then_enable_rebuilds_the_current_presentation() {
        let mut f = fixture();
        f.load(vec![snap(1, Role::Button, "Save", StateSet::FOCUSABLE)]);
        f.focus(1);
        let before = f.out.shown().len();
        f.settings(|s| s.braille.enabled = false);
        let mut fx = ReaderEffects::new();
        f.reader.braille_on_settings(&mut fx);
        f.pump(&fx);
        assert!(f.reader.braille.last.is_none());
        f.settings(|s| s.braille.enabled = true);
        let mut fx = ReaderEffects::new();
        f.reader.braille_on_settings(&mut fx);
        f.pump(&fx);
        let shown = braille_shows(&fx);
        assert_eq!(shown.len(), 1, "enable re-presents current focus");
        assert_eq!(shown[0].kind, PresentKind::Focus);
        assert!(shown[0].regions.iter().any(|r| r.text.contains("Save")));
        assert_eq!(f.out.shown().len(), before + 1);
    }

    #[test]
    fn braille_ready_uses_the_atomic_sink_link_not_stale_messages() {
        let mut f = fixture();
        // The sink reports Waiting although the cached state was Ready at install time.
        f.out.set_link(BrailleLink::Waiting);
        f.load(vec![
            snap(1, Role::Button, "Save", StateSet::FOCUSABLE),
            snap(2, Role::Button, "Later", StateSet::FOCUSABLE),
        ]);
        f.focus(1);
        assert!(f.out.shown().is_empty(), "gated on out.link() Waiting");
        // Ready becomes visible through the atomic link without a State message.
        f.out.set_link(BrailleLink::Ready(Arc::new(ReadyInfo::new(
            40, 1, 8, "vr", "Virtual",
        ))));
        f.focus(2);
        assert!(!f.out.shown().is_empty(), "gated on out.link() Ready");
        let n = f.out.shown().len();
        // Lost via atomic link gates immediately even before the State message arrives.
        f.out.set_link(BrailleLink::Lost);
        f.focus(1);
        assert_eq!(f.out.shown().len(), n);
    }

    #[test]
    fn computer_braille_never_makes_terminal_and_editable_braille_literary() {
        let mut f = fixture();
        f.settings(|s| {
            s.braille.computer_braille = gorca_braille::ComputerBraille::Never;
        });
        f.load(vec![
            snap(1, Role::Terminal, "term", StateSet::FOCUSABLE),
            snap(
                2,
                Role::TextEntry,
                "field",
                StateSet::FOCUSABLE | StateSet::EDITABLE,
            ),
        ]);
        let fx = f.focus(1);
        let p = f.out.last();
        assert_eq!(p.kind, PresentKind::Focus);
        assert!(
            p.regions.iter().all(|r| r.style == StyleHint::Literary),
            "terminal regions must be Literary with never: {:?}",
            p.regions
        );
        let _ = fx;
        f.focus(2);
        let p = f.out.last();
        assert!(
            p.regions.iter().all(|r| r.style == StyleHint::Literary),
            "editable field regions must be Literary with never: {:?}",
            p.regions
        );
        f.track_text(2, "abc", 1);
        let p = f.out.last();
        assert_eq!(p.regions[0].style, StyleHint::Literary);
    }

    fn three_zone_line_model() -> LineModel {
        use crate::review::model::{
            Completeness, Line, LineSource, Zone, ZoneKind, ZoneTarget, flat_line_starts,
            next_model_id,
        };
        let zone = |n, text: &str| Zone {
            node: ZoneTarget::Node(key(n)),
            kind: ZoneKind::Object,
            text: Arc::from(text),
            rect: None,
            name: None,
            label_like: false,
        };
        let lines = vec![Line {
            zones: 0..3,
            top: 0,
            bottom: 20,
            text: Arc::from("aa bbb cccc"),
        }];
        let flat_starts = flat_line_starts(&lines);
        LineModel {
            id: next_model_id(),
            app: key(1).app,
            surface: key(1),
            source: LineSource::Geometry,
            lines: lines.into_boxed_slice(),
            zones: vec![zone(1, "aa"), zone(2, "bbb"), zone(3, "cccc")].into_boxed_slice(),
            by_node: std::collections::HashMap::new(),
            checks: Box::new([]),
            texts: std::collections::HashMap::new(),
            built_rev: 0,
            built_at: Instant::now(),
            completeness: Completeness::Complete,
            clip: gorca_model::Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            },
            mirror_backed: false,
            focus_line: None,
            secret_lines: None,
            flat_starts,
        }
    }

    #[test]
    fn multi_zone_screen_review_cursor_uses_the_joined_line_column() {
        let mut f = fixture();
        let model = Arc::new(three_zone_line_model());
        let pos = crate::review::flat::pos_at(&model, 0, 2, 1).expect("pos");
        assert_eq!(
            Reader::flat_cursor_scalar(&model, &pos),
            Some(8),
            "zone 2 offset 1 is column 2+1+3+1+1"
        );
        f.reader.mode = Mode::Review {
            origin: crate::review::ReviewOrigin {
                node: ReviewNode::Node(key(3)),
                from: ReviewFrom::Focus,
            },
            cursor: crate::review::ReviewCursor {
                nav: ReviewNode::Node(key(3)),
                pos: ReviewPos::Screen(Some(pos)),
            },
        };
        f.reader.review.cur = Some(model);
        let mut fx = ReaderEffects::new();
        f.reader.braille_review_current(&mut fx);
        f.pump(&fx);
        let p = f.out.last();
        assert_eq!(p.kind, PresentKind::Review);
        assert_eq!(p.regions[0].text.as_ref(), "aa bbb cccc");
        assert_eq!(
            p.cursor,
            Some(Anchor {
                region: 0,
                offset: 8
            })
        );
    }

    #[test]
    fn rapid_cached_focus_renders_braille_immediately_while_speech_stays_held() {
        let mut f = fixture();
        f.load(vec![
            snap(1, Role::Button, "One", StateSet::FOCUSABLE),
            snap(2, Role::Button, "Two", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        let first = f.focus_at(1, t0);
        assert!(
            !spoken_texts(&first).is_empty(),
            "the first focus speaks at once"
        );
        assert_eq!(braille_shows(&first).len(), 1);

        let t1 = t0 + Duration::from_millis(5);
        let fx = f.focus_at(2, t1);
        assert!(
            spoken_texts(&fx).is_empty(),
            "speech is still held by STORM_HOLD"
        );
        let shows = braille_shows(&fx);
        assert_eq!(
            shows.len(),
            1,
            "braille renders the cached focus immediately"
        );
        let p = &shows[0];
        assert_eq!(p.kind, PresentKind::Focus);
        assert_eq!(p.epoch, f.epoch.current(), "new epoch");
        assert!(!p.withheld);
        assert!(p.regions.iter().any(|r| r.text.contains("Two")));
        assert!(p.regions.iter().all(|r| !r.text.contains("One")));

        let settled = f.handle_at(ReaderMsg::Timer, t1 + crate::present::STORM_HOLD);
        let said = spoken_texts(&settled);
        assert!(
            said.iter().any(|s| s.contains("Two")),
            "the held speech settles unchanged: {said:?}"
        );
        assert!(
            braille_shows(&settled).is_empty(),
            "settling to the same visual state suppresses the duplicate Show"
        );
        assert_eq!(f.reader.braille_counters().shows_duplicate, 1);
    }

    #[test]
    fn rapid_cached_focus_does_not_bypass_role_settle_duplicate_gate_secret_or_mode() {
        // Role settle_delay is not bypassed: a rapid cached menu item waits with its speech.
        let mut f = fixture();
        f.load(vec![
            snap(1, Role::Button, "One", StateSet::FOCUSABLE),
            snap(2, Role::MenuItem, "Open", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        f.focus_at(1, t0);
        let t1 = t0 + Duration::from_millis(5);
        let fx = f.focus_at(2, t1);
        assert!(spoken_texts(&fx).is_empty());
        assert!(
            braille_shows(&fx).is_empty(),
            "role settle_delay not bypassed"
        );
        let settled = f.handle_at(ReaderMsg::Timer, t1 + crate::focus::FOCUS_FLAP_DELAY);
        assert!(!braille_shows(&settled).is_empty());
        assert!(!spoken_texts(&settled).is_empty());

        // Duplicate focus handling runs first: no early braille.
        let mut f = fixture();
        f.load(vec![snap(1, Role::Button, "One", StateSet::FOCUSABLE)]);
        let t0 = f.now;
        f.focus_at(1, t0);
        let fx = f.focus_at(1, t0 + Duration::from_millis(1));
        assert!(braille_shows(&fx).is_empty());
        assert!(spoken_texts(&fx).is_empty());
        assert_eq!(f.reader.duplicate_focus_dropped, 1);

        // Gate off: no immediate or settled focus braille.
        let mut f = fixture();
        f.settings(|s| s.braille.focus = false);
        f.load(vec![
            snap(1, Role::Button, "One", StateSet::FOCUSABLE),
            snap(2, Role::Button, "Two", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        let _ = f.focus_at(1, t0);
        let fx = f.focus_at(2, t0 + Duration::from_millis(5));
        assert!(braille_shows(&fx).is_empty());
        let settled = f.handle_at(
            ReaderMsg::Timer,
            t0 + Duration::from_millis(5) + crate::present::STORM_HOLD,
        );
        assert!(braille_shows(&settled).is_empty());

        // Non-Focus mode: only the immediate bypass is refused.
        let mut f = fixture();
        f.load(vec![
            snap(1, Role::Button, "One", StateSet::FOCUSABLE),
            snap(2, Role::Button, "Two", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        f.focus_at(1, t0);
        f.reader.mode = Mode::InputHelp {
            resume: crate::mode::BaseMode::Focus,
        };
        let fx = f.focus_at(2, t0 + Duration::from_millis(5));
        assert!(
            braille_shows(&fx).is_empty(),
            "non-Focus mode is not rendered early"
        );

        // Secret: immediate braille is the withheld marker with no leaked content.
        let mut f = fixture();
        f.load(vec![
            snap(1, Role::Button, "One", StateSet::FOCUSABLE),
            Arc::new(
                (*snap(2, Role::TextEntry, "hunter2", StateSet::FOCUSABLE))
                    .clone()
                    .force_secret(),
            ),
        ]);
        let t0 = f.now;
        f.focus_at(1, t0);
        let fx = f.focus_at(2, t0 + Duration::from_millis(5));
        assert!(spoken_texts(&fx).is_empty());
        let shows = braille_shows(&fx);
        assert_eq!(shows.len(), 1);
        let p = &shows[0];
        assert!(p.withheld);
        assert_eq!(p.kind, PresentKind::Focus);
        assert_eq!(p.epoch, f.epoch.current());
        assert!(p.cursor.is_none() && p.selection.is_none());
        assert!(p.regions.iter().all(|r| r.route.spans().is_empty()));
        assert!(!p.regions.iter().any(|r| r.text.contains("hunter2")));
    }

    #[test]
    fn a_10k_focus_storm_is_bounded_to_the_two_ms_window_and_last_focus_wins() {
        let mut f = fixture();
        f.load(vec![
            snap(1, Role::Button, "N1", StateSet::FOCUSABLE),
            snap(2, Role::Button, "N2", StateSet::FOCUSABLE),
            snap(3, Role::Button, "N3", StateSet::FOCUSABLE),
            snap(4, Role::Button, "N4", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        let mut timers = std::collections::BTreeSet::new();
        let mut shows = 0usize;
        let fx = f.focus_at(1, t0);
        shows += braille_shows(&fx).len();
        add_timers(&fx, &mut timers);
        for i in 1..10_000u64 {
            let now = t0 + Duration::from_micros(i * 100);
            while let Some(&due) = timers.first() {
                if due > now {
                    break;
                }
                timers.remove(&due);
                let fx = f.reader.handle(ReaderMsg::Timer, due);
                shows += braille_shows(&fx).len();
                add_timers(&fx, &mut timers);
            }
            let fx = f.reader.handle(
                ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged {
                    node: key(1 + i % 4),
                }),
                now,
            );
            shows += braille_shows(&fx).len();
            add_timers(&fx, &mut timers);
        }
        let end = t0 + Duration::from_secs(1);
        while let Some(&due) = timers.first() {
            if due > end {
                break;
            }
            timers.remove(&due);
            let fx = f.reader.handle(ReaderMsg::Timer, due);
            shows += braille_shows(&fx).len();
            add_timers(&fx, &mut timers);
        }
        let trailing = shows.saturating_sub(1);
        assert!(
            trailing <= 500,
            "10k focus events/s must stay at the 500/s long-run rate after the leading edge, got {shows} total"
        );
        let last = f.reader.braille.last.as_ref().expect("a final frame");
        assert!(last.regions.iter().any(|r| r.text.contains("N4")));
        assert!(!last.regions.iter().any(|r| r.text.contains("N1")));
    }

    #[test]
    fn superseded_focus_and_stale_replies_cannot_emit_braille() {
        let mut f = fixture();
        f.load(vec![
            snap(1, Role::Button, "One", StateSet::FOCUSABLE),
            snap(2, Role::Button, "Two", StateSet::FOCUSABLE),
            snap(3, Role::Button, "Three", StateSet::FOCUSABLE),
            snap(4, Role::Button, "Four", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        f.focus_at(1, t0);
        let t1 = t0 + Duration::from_millis(5);
        let show2 = f.focus_at(2, t1);
        assert_eq!(braille_shows(&show2).len(), 1);
        // Inside the window: focus 3 is pending on the shared trailing slot.
        let pending = f.focus_at(3, t1 + Duration::from_millis(1));
        assert!(braille_shows(&pending).is_empty());
        let deadline = t1 + BRAILLE_COALESCE;
        assert!(
            pending
                .iter()
                .any(|e| matches!(e, ReaderEffect::ArmTimer(at) if *at == deadline))
        );
        // Focus 4 arrives after the window has elapsed: it is the leading edge and drops 3.
        let show4 = f.focus_at(4, t1 + Duration::from_millis(3));
        let shows = braille_shows(&show4);
        assert_eq!(shows.len(), 1);
        assert!(shows[0].regions.iter().any(|r| r.text.contains("Four")));
        // The superseded timer for focus 3 cannot emit anything now.
        let stale_timer = f.handle_at(ReaderMsg::Timer, deadline);
        assert!(braille_shows(&stale_timer).is_empty());

        // A stale-epoch focus reply is dropped before any braille work.
        let epoch = f.epoch.current();
        let fx = f.reader.handle(
            ReaderMsg::Reply(crate::reader::QueryReply {
                node: key(1),
                epoch: Epoch(epoch.0.saturating_sub(1)),
                kind: crate::reader::FetchKind::Focus,
                result: Ok(snap(1, Role::Button, "One", StateSet::FOCUSABLE)),
            }),
            f.now,
        );
        assert!(braille_shows(&fx).is_empty());
        assert!(spoken_texts(&fx).is_empty());
        assert_eq!(f.reader.stale_replies_dropped, 1);
    }

    #[test]
    fn braille_counters_snapshot_tracks_shows_and_denied_routes() {
        let mut f = fixture();
        assert_eq!(f.reader.braille_counters(), BrailleCounters::default());
        f.load(vec![snap(1, Role::Button, "Save", StateSet::FOCUSABLE)]);
        f.focus(1);
        assert_eq!(f.reader.braille_counters().shows, 1);
        let p = f.out.last();
        let fx = f.route(p.id, CellRoute::None);
        assert!(braille_shows(&fx).is_empty());
        let c = f.reader.braille_counters();
        assert_eq!(c.route_denied, 1);
        assert_eq!(c.route_stale, 0);
        assert_eq!(c.shows_withheld, 0);
        assert_eq!(c.notices_spoken, 0);
    }
    #[test]
    fn key_during_focus_hold_or_role_settle_emits_only_the_current_epoch() {
        // A key advances the shared epoch while the rapid focus waits for STORM_HOLD. The queued
        // early Show is rejected as stale and the settled Show carries the current epoch.
        let mut f = fixture();
        f.load(vec![
            snap(1, Role::Button, "One", StateSet::FOCUSABLE),
            snap(2, Role::Button, "Two", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        let first = f.focus_at(1, t0);
        assert_eq!(braille_shows(&first).len(), 1);
        let t1 = t0 + Duration::from_millis(1);
        let pending = f.focus_at(2, t1);
        assert!(
            braille_shows(&pending).is_empty(),
            "focus 2 waits inside the 2 ms window"
        );
        assert!(matches!(
            f.reader.braille.pending,
            Some(BraillePending::Focus { .. })
        ));
        let _ = f.epoch.advance();
        let current = f.epoch.current();
        let stale = f.handle_at(ReaderMsg::Timer, t0 + BRAILLE_COALESCE);
        assert!(
            braille_shows(&stale).is_empty(),
            "the old-epoch pending focus cannot emit"
        );
        let settled = f.handle_at(ReaderMsg::Timer, t1 + crate::present::STORM_HOLD);
        let shows = braille_shows(&settled);
        assert_eq!(shows.len(), 1, "settled focus emits one Show");
        assert_eq!(shows[0].epoch, current, "Show carries the current epoch");
        assert!(shows[0].regions.iter().any(|r| r.text.contains("Two")));

        // A 30 ms role settle has no early frame; a key during it must not give the settled
        // focus an old-epoch Show either.
        let mut f = fixture();
        f.load(vec![
            snap(1, Role::Button, "One", StateSet::FOCUSABLE),
            snap(2, Role::MenuItem, "Open", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        let first = f.focus_at(1, t0);
        assert_eq!(braille_shows(&first).len(), 1);
        let t1 = t0 + Duration::from_millis(5);
        let waiting = f.focus_at(2, t1);
        assert!(braille_shows(&waiting).is_empty());
        let _ = f.epoch.advance();
        let current = f.epoch.current();
        let settled = f.handle_at(ReaderMsg::Timer, t1 + crate::focus::FOCUS_FLAP_DELAY);
        let shows = braille_shows(&settled);
        assert!(!shows.is_empty(), "role settle eventually presents");
        assert!(
            shows.iter().all(|p| p.epoch == current),
            "every Show after the key uses the current epoch: {shows:?}"
        );
        assert!(
            shows
                .iter()
                .any(|p| p.regions.iter().any(|r| r.text.contains("Open")))
        );
    }

    #[test]
    fn a_state_reply_after_a_key_uses_the_current_epoch_and_old_presented_node_is_ignored() {
        let mut f = fixture();
        f.load(vec![snap(1, Role::CheckBox, "Check", StateSet::FOCUSABLE)]);
        let t0 = f.now;
        let _ = f.focus_at(1, t0);
        let _ = f.epoch.advance();
        let current = f.epoch.current();
        let changed = snap(
            1,
            Role::CheckBox,
            "Check",
            StateSet::FOCUSABLE | StateSet::CHECKED,
        );
        let fx = f.handle_at(
            ReaderMsg::Reply(crate::reader::QueryReply {
                node: key(1),
                epoch: current,
                kind: crate::reader::FetchKind::StateChange,
                result: Ok(changed),
            }),
            t0 + Duration::from_millis(5),
        );
        let shows = braille_shows(&fx);
        assert_eq!(shows.len(), 1, "the state change emits a Change frame");
        assert_eq!(shows[0].kind, PresentKind::Change);
        assert_eq!(shows[0].epoch, current, "Change carries the current epoch");

        // A state reply for the previously presented node after a new focus's early Show must
        // not overwrite that newer visual state.
        let mut f = fixture();
        f.load(vec![
            snap(1, Role::CheckBox, "Old", StateSet::FOCUSABLE),
            snap(2, Role::Button, "New", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        let _ = f.focus_at(1, t0);
        let t1 = t0 + Duration::from_millis(5);
        let early = f.focus_at(2, t1);
        assert_eq!(braille_shows(&early).len(), 1);
        let current = f.epoch.current();
        let changed = snap(
            1,
            Role::CheckBox,
            "Old",
            StateSet::FOCUSABLE | StateSet::CHECKED,
        );
        let fx = f.handle_at(
            ReaderMsg::Reply(crate::reader::QueryReply {
                node: key(1),
                epoch: current,
                kind: crate::reader::FetchKind::StateChange,
                result: Ok(changed),
            }),
            t1 + Duration::from_millis(1),
        );
        assert!(
            braille_shows(&fx).is_empty(),
            "an old presented node's state reply cannot overwrite the new focus"
        );
        let last = f.reader.braille.last.clone().expect("new focus frame");
        assert!(last.regions.iter().any(|r| r.text.contains("New")));
        assert!(last.regions.iter().all(|r| !r.text.contains("Old")));
    }

    #[test]
    fn a_notice_inside_the_window_preserves_a_pending_focus() {
        let mut f = fixture();
        f.load(vec![
            snap(1, Role::Button, "One", StateSet::FOCUSABLE),
            snap(2, Role::Button, "Two", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        let first = f.focus_at(1, t0);
        assert_eq!(braille_shows(&first).len(), 1);
        let t1 = t0 + Duration::from_millis(1);
        let pending = f.focus_at(2, t1);
        assert!(braille_shows(&pending).is_empty());
        assert!(matches!(
            f.reader.braille.pending,
            Some(BraillePending::Focus { .. })
        ));
        let old_deadline = f
            .reader
            .braille
            .pending_deadline
            .expect("focus pending deadline");
        f.now = t1;
        f.reader.now = t1;
        let mut notice = ReaderEffects::new();
        f.reader.braille_notice_text("Notice", &mut notice);
        f.pump(&notice);
        let notice_shows = braille_shows(&notice);
        assert_eq!(notice_shows.len(), 1);
        assert_eq!(notice_shows[0].kind, PresentKind::Notice);
        assert!(
            matches!(
                f.reader.braille.pending,
                Some(BraillePending::Focus { ref node, .. }) if *node == key(2)
            ),
            "the notice must not clear the queued focus"
        );
        let new_deadline = t1 + BRAILLE_COALESCE;
        assert_eq!(f.reader.braille.pending_deadline, Some(new_deadline));
        assert!(new_deadline > old_deadline);
        assert!(
            notice
                .iter()
                .any(|e| matches!(e, ReaderEffect::ArmTimer(at) if *at == new_deadline)),
            "the preserved pending focus is rescheduled from the notice Show"
        );
        let early = f.handle_at(ReaderMsg::Timer, old_deadline);
        assert!(braille_shows(&early).is_empty());
        let rendered = f.handle_at(ReaderMsg::Timer, new_deadline);
        let shows = braille_shows(&rendered);
        assert_eq!(
            shows.len(),
            1,
            "the preserved focus renders at its deadline"
        );
        assert_eq!(shows[0].kind, PresentKind::Focus);
        assert_eq!(shows[0].epoch, f.epoch.current());
        assert!(shows[0].regions.iter().any(|r| r.text.contains("Two")));
        assert!(spoken_texts(&rendered).is_empty(), "speech is still held");
    }

    #[test]
    fn the_shared_pending_slot_replaces_a_queued_caret_with_the_latest_focus() {
        let mut f = fixture();
        f.load(vec![
            snap(
                7,
                Role::TextEntry,
                "Field",
                StateSet::EDITABLE | StateSet::FOCUSED,
            ),
            snap(8, Role::Button, "Two", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        let focused = f.focus_at(7, t0);
        assert_eq!(braille_shows(&focused).len(), 1);
        let _ = f.track_text(7, "abcdef", 0);
        let t1 = t0 + Duration::from_millis(1);
        let caret = f.handle_at(
            ReaderMsg::Text(TextMsg::Caret {
                node: key(7),
                offset: 1,
            }),
            t1,
        );
        assert!(
            braille_shows(&caret).is_empty(),
            "caret coalesces inside window"
        );
        assert!(matches!(
            f.reader.braille.pending,
            Some(BraillePending::Caret { .. })
        ));
        let focus = f.focus_at(8, t1);
        assert!(
            braille_shows(&focus).is_empty(),
            "the latest focus replaces the queued caret in the shared slot"
        );
        assert!(matches!(
            f.reader.braille.pending,
            Some(BraillePending::Focus { ref node, .. }) if *node == key(8)
        ));
        let flushed = f.handle_at(ReaderMsg::Timer, t0 + BRAILLE_COALESCE);
        let shows = braille_shows(&flushed);
        assert_eq!(shows.len(), 1, "only the latest pending state renders");
        assert_eq!(shows[0].kind, PresentKind::Focus);
        assert_eq!(shows[0].epoch, f.epoch.current());
        assert!(shows[0].regions.iter().any(|r| r.text.contains("Two")));
        assert!(shows[0].regions.iter().all(|r| !r.text.contains("abcdef")));
    }

    #[test]
    fn a_rapid_cached_focus_composes_its_ir_once_for_braille_and_speech() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Debug)]
        struct CountingExtension(Arc<AtomicUsize>);

        impl crate::AppExt for CountingExtension {
            fn on_event(&self, _ev: &gorca_model::NodeEvent) -> crate::ExtVerdict {
                crate::ExtVerdict::Pass
            }
            fn present(
                &self,
                _node: &crate::ExtNode,
                _ctx: PresentContext,
                _epoch: u64,
            ) -> Option<Vec<gorca_model::Segment>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                None
            }
            fn command(&self, _ext: &str, _local: u32) {}
        }

        #[derive(Debug)]
        struct CountingSource(Arc<CountingExtension>);

        impl crate::ExtSource for CountingSource {
            fn attach(
                &self,
                _app: AppId,
                _info: &gorca_model::AppInfo,
            ) -> Option<Arc<dyn crate::AppExt>> {
                Some(self.0.clone())
            }
            fn detach(&self, _app: AppId) {}
            fn for_app(&self, _app: AppId) -> Option<Arc<dyn crate::AppExt>> {
                Some(self.0.clone())
            }
            fn set_sink(&self, _sink: Arc<dyn crate::ExtSink>) {}
        }

        #[derive(Debug)]
        struct CountingPolicy(Arc<AtomicUsize>);

        impl crate::builtin_ext::AppPolicy for CountingPolicy {
            fn decide(
                &self,
                _view: &crate::builtin_ext::PolicyView<'_>,
            ) -> crate::builtin_ext::PolicyVerdict {
                self.0.fetch_add(1, Ordering::SeqCst);
                crate::builtin_ext::PolicyVerdict::Default
            }
        }

        let mut f = fixture();
        let presents = Arc::new(AtomicUsize::new(0));
        let policies = Arc::new(AtomicUsize::new(0));
        f.reader = f
            .reader
            .with_ext(Arc::new(CountingSource(Arc::new(CountingExtension(
                Arc::clone(&presents),
            )))));
        f.reader = f
            .reader
            .with_app_policy(Arc::new(CountingPolicy(Arc::clone(&policies))));
        f.reader.dir.set_policy(app(), true);
        f.load(vec![
            snap(1, Role::Button, "One", StateSet::FOCUSABLE),
            snap(2, Role::Button, "Two", StateSet::FOCUSABLE),
        ]);
        let t0 = f.now;
        let _ = f.focus_at(1, t0);
        assert_eq!(presents.load(Ordering::SeqCst), 1);
        assert_eq!(policies.load(Ordering::SeqCst), 1);
        let t1 = t0 + Duration::from_millis(5);
        let early = f.focus_at(2, t1);
        assert_eq!(braille_shows(&early).len(), 1);
        assert_eq!(
            presents.load(Ordering::SeqCst),
            2,
            "extension present runs once for the early cached frame"
        );
        assert_eq!(
            policies.load(Ordering::SeqCst),
            2,
            "policy runs once for the early cached frame"
        );
        let settled = f.handle_at(ReaderMsg::Timer, t1 + crate::present::STORM_HOLD);
        assert!(
            spoken_texts(&settled).iter().any(|s| s.contains("Two")),
            "speech settles from the same cached IR"
        );
        assert_eq!(
            presents.load(Ordering::SeqCst),
            2,
            "settling reuses the cached IR without another extension call"
        );
        assert_eq!(
            policies.load(Ordering::SeqCst),
            2,
            "settling reuses the cached IR without another policy call"
        );
        assert!(braille_shows(&settled).is_empty());
    }
}
