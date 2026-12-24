// SPDX-License-Identifier: GPL-3.0-or-later
//! Reader-side experience collection and explicit commands (ADR-0039 §4.1, §7).
//!
//! Collection happens only on explicit navigation commands after the fail-closed privacy gate;
//! a flag-off runtime returns before allocating an event. `info.suggestions` is the one adaptive
//! surface (baseline order when off/cold), `experience.reset` asks for scope/all confirmation,
//! and the reserved map commands fail closed to the elements list with a report-gated notice.

use std::sync::Arc;
use std::time::Instant;

use gorca_config::ContextName;
use gorca_exp::types::{REASON_MODEL, REASON_PRIOR};
use gorca_exp::{
    CmdCode, ContextFeatures, ExperiencePolicy, ExplainRecord, HeuristicPolicy, Prediction,
};
use gorca_i18n::{MsgId as M, t};
use gorca_input_api::{CmdId, KeyIntent, Modifiers};
use gorca_layer::bounds::MAX_DEPTH_CLASS;
use gorca_layer::{ChannelCode, DwellBucket, ExpEvent, ModeCode, NodeClass, OutcomeCode};
use gorca_model::sem::{SemFlags, SemRole};
use gorca_model::{ChildList, NodeKey, NodeSnapshot};

use super::runtime::{ExperienceRuntime, ResetDispatch, ResetOutcome, current_day};
use crate::chooser::sources::map::MapSource;
use crate::chooser::sources::suggestions::{ResetSource, SuggestionEntry, SuggestionsSource};
use crate::commands::CoreCmd;
use crate::commands::info::ancestry;
use crate::map::MapLookup;
use crate::mode::{BaseMode, Mode};
use crate::present::node::is_secret;
use crate::reader::{Reader, ReaderEffects};
use crate::representation::{DEFAULT_CONTEXT, RelatedLookup};
use crate::review::cursor::ReviewNode;

/// General navigation candidates (Focus/Review), deterministic baseline order, at most 16.
const GENERAL_CANDIDATES: [CoreCmd; 16] = [
    CoreCmd::ObjectNext,
    CoreCmd::ObjectPrev,
    CoreCmd::ObjectParent,
    CoreCmd::ObjectFirstChild,
    CoreCmd::ObjectNextInFlow,
    CoreCmd::ObjectPrevInFlow,
    CoreCmd::ReviewNextLine,
    CoreCmd::ReviewPrevLine,
    CoreCmd::ReviewNextWord,
    CoreCmd::ReviewPrevWord,
    CoreCmd::ReviewNextChar,
    CoreCmd::ReviewPrevChar,
    CoreCmd::ReviewTop,
    CoreCmd::ReviewBottom,
    CoreCmd::ReviewNextPage,
    CoreCmd::ReviewPrevPage,
];

/// Browse navigation candidates in deterministic baseline order, at most 16.
const BROWSE_CANDIDATES: [CoreCmd; 16] = [
    CoreCmd::BrowseCursorNextLine,
    CoreCmd::BrowseCursorPrevLine,
    CoreCmd::BrowseCursorNextWord,
    CoreCmd::BrowseCursorPrevWord,
    CoreCmd::BrowseCursorPageDown,
    CoreCmd::BrowseCursorPageUp,
    CoreCmd::QuicknavNextHeading,
    CoreCmd::QuicknavPrevHeading,
    CoreCmd::QuicknavNextLink,
    CoreCmd::QuicknavPrevLink,
    CoreCmd::QuicknavNextLandmark,
    CoreCmd::QuicknavPrevLandmark,
    CoreCmd::BrowseContainerStart,
    CoreCmd::BrowseContainerEnd,
    CoreCmd::BrowseActivate,
    CoreCmd::BrowseFind,
];

/// Core context of a base mode (only Focus/Browse/Review are base modes).
#[must_use]
pub fn context_name_of_base(base: BaseMode) -> ContextName {
    match base {
        BaseMode::Focus => ContextName::Focus,
        BaseMode::Browse { .. } => ContextName::Browse,
        BaseMode::Review { .. } => ContextName::Review,
    }
}

/// Eligible navigation command ids for one context, deterministic baseline order (<= 16).
#[must_use]
pub fn navigation_candidates_for_context(context: ContextName) -> Vec<u16> {
    let list: &[CoreCmd] = match context {
        ContextName::Browse => &BROWSE_CANDIDATES,
        ContextName::Global
        | ContextName::Focus
        | ContextName::Review
        | ContextName::Chooser
        | ContextName::Prompt
        | ContextName::Map => &GENERAL_CANDIDATES,
    };
    list.iter()
        .filter(|c| c.is_implemented() && c.spec().contexts.allows(context))
        .map(|c| *c as u16)
        .collect()
}

/// Eligible navigation command ids in the general order (public seam for diagnostics/tests).
#[must_use]
pub fn navigation_candidates(_runtime: &ExperienceRuntime) -> Vec<u16> {
    GENERAL_CANDIDATES.iter().map(|c| *c as u16).collect()
}

/// Whether a core command id is a navigation candidate in any base context.
#[must_use]
pub fn is_navigation_candidate(command: u16) -> bool {
    let Some(cmd) = CoreCmd::from_id(CmdId(u32::from(command))) else {
        return false;
    };
    GENERAL_CANDIDATES.contains(&cmd) || BROWSE_CANDIDATES.contains(&cmd)
}

/// Map a plugin quick-nav class code (document category bit index) to the browse quick-nav
/// suggestion command it can annotate. Unknown codes produce no suggestion.
fn hint_quicknav_command(class_code: u16) -> Option<CoreCmd> {
    match class_code {
        0..=6 => Some(CoreCmd::QuicknavNextHeading),
        7..=9 => Some(CoreCmd::QuicknavNextLink),
        10..=17 => Some(CoreCmd::QuicknavNextFormField),
        18..=20 => Some(CoreCmd::QuicknavNextLandmark),
        22..=23 => Some(CoreCmd::QuicknavNextTable),
        24..=25 => Some(CoreCmd::QuicknavNextList),
        27 => Some(CoreCmd::QuicknavNextGraphic),
        30..=31 => Some(CoreCmd::QuicknavNextFrame),
        _ => None,
    }
}

fn candidate_commands(context: ContextName) -> Vec<CoreCmd> {
    let list: &[CoreCmd] = match context {
        ContextName::Browse => &BROWSE_CANDIDATES,
        ContextName::Global
        | ContextName::Focus
        | ContextName::Review
        | ContextName::Chooser
        | ContextName::Prompt
        | ContextName::Map => &GENERAL_CANDIDATES,
    };
    list.iter()
        .copied()
        .filter(|c| c.is_implemented() && c.spec().contexts.allows(context))
        .collect()
}

fn mode_code_of(mode: Mode) -> Option<u8> {
    match mode {
        Mode::Focus => Some(ModeCode::Focus.code()),
        Mode::Browse { .. } => Some(ModeCode::Browse.code()),
        Mode::Review { .. } => Some(ModeCode::Review.code()),
        Mode::Chooser { .. } => Some(ModeCode::Chooser.code()),
        Mode::Prompt { .. } => Some(ModeCode::Prompt.code()),
        Mode::Map { .. } => Some(ModeCode::Map.code()),
        Mode::PassThrough { .. } | Mode::InputHelp { .. } => None,
    }
}

fn outcome_for(cmd: CoreCmd, prev: Option<u16>) -> OutcomeCode {
    if prev == Some(cmd as u16) {
        return OutcomeCode::Repeated;
    }
    if matches!(cmd, CoreCmd::ReviewActivate | CoreCmd::BrowseActivate) {
        return OutcomeCode::Activated;
    }
    if matches!(
        cmd,
        CoreCmd::ObjectParent
            | CoreCmd::ObjectPrev
            | CoreCmd::ObjectPrevInFlow
            | CoreCmd::ReviewPrevLine
            | CoreCmd::ReviewPrevWord
            | CoreCmd::ReviewPrevChar
            | CoreCmd::ReviewPrevPage
            | CoreCmd::BrowseCursorPrevLine
            | CoreCmd::BrowseCursorPrevWord
            | CoreCmd::BrowseCursorPrevChar
            | CoreCmd::BrowseCursorPageUp
            | CoreCmd::BrowseToggle
    ) {
        return OutcomeCode::Back;
    }
    OutcomeCode::Advanced
}

fn dwell_bucket(elapsed: std::time::Duration) -> DwellBucket {
    let ms = elapsed.as_millis();
    if ms < 250 {
        DwellBucket::Under250Ms
    } else if ms < 1000 {
        DwellBucket::Under1S
    } else if ms < 3000 {
        DwellBucket::Under3S
    } else {
        DwellBucket::Over3S
    }
}

fn landmark_of(role: SemRole) -> u8 {
    if role == SemRole::Navigation {
        1
    } else if role == SemRole::Search {
        2
    } else if role == SemRole::Main {
        3
    } else if role == SemRole::Banner {
        4
    } else if role == SemRole::ContentInfo {
        5
    } else if role == SemRole::Complementary {
        6
    } else if role == SemRole::Form {
        7
    } else if role == SemRole::Region {
        8
    } else {
        0
    }
}

fn status_of(flags: SemFlags) -> u8 {
    let mut status = 0u8;
    if flags.contains(SemFlags::REQUIRED) {
        status |= 1;
    }
    if flags.contains(SemFlags::BUSY) {
        status |= 1 << 1;
    }
    if flags.contains(SemFlags::MODAL) {
        status |= 1 << 2;
    }
    if flags.contains(SemFlags::MULTILINE) {
        status |= 1 << 3;
    }
    if flags.contains(SemFlags::VISITED) {
        status |= 1 << 4;
    }
    if flags.contains(SemFlags::HAS_ERROR_MESSAGE) {
        status |= 1 << 5;
    }
    status
}

fn zero_node_class() -> NodeClass {
    NodeClass {
        role: 0,
        parent_role: 0,
        depth: 0,
        flags: 0,
        children: 0,
        has_text: false,
        view_mask: 1,
        status: 0,
        landmark: 0,
    }
}

fn suggestion_reason(item: &gorca_exp::ExplainItem) -> Option<M> {
    if item.transition_count > 0 {
        Some(M::SuggestReasonTransition)
    } else if item.freq_norm > 0 {
        Some(M::SuggestReasonFrequent)
    } else if item.recency_norm > 0 {
        Some(M::SuggestReasonRecent)
    } else if item.outcome_norm > 0 {
        Some(M::SuggestReasonOutcome)
    } else {
        None
    }
}

fn suggestion_reason_for(record: &ExplainRecord, item: &gorca_exp::ExplainItem) -> Option<M> {
    if record.reason_codes & REASON_MODEL != 0 {
        Some(M::SuggestReasonLearned)
    } else {
        suggestion_reason(item)
    }
}

impl Reader {
    /// Whether the current mode/node may contribute a text-free experience event. Runs before
    /// any key, hash or event construction (ADR-0039 LC-5).
    fn experience_node_key(&self) -> Option<NodeKey> {
        if let Mode::Review { cursor, .. } = self.mode {
            match cursor.nav {
                ReviewNode::Node(k) => Some(k),
                ReviewNode::Doc { .. } | ReviewNode::Desktop => self.current_node(),
            }
        } else {
            self.current_node()
        }
    }

    /// Fail-closed eligibility gate: private window, sensitive app, terminal, secret/password,
    /// redacted/editable fields and the terminal secret hold exclude the node completely.
    fn experience_eligible_snapshot(&self, key: NodeKey) -> Option<Arc<NodeSnapshot>> {
        if self.dir.in_private_window(key)
            || self.dir.app_sensitive(key.app)
            || self.dir.app_has_terminal(key.app)
            || self.term_secret_held()
        {
            return None;
        }
        let snap = self.dir.lookup(key).hit()?;
        let entry = self.fused_entry(&snap);
        if is_secret(&entry, &snap) || snap.is_sensitive() {
            return None;
        }
        if entry.sem.flags.contains(SemFlags::EDITABLE) {
            return None;
        }
        if matches!(
            entry.sem.role,
            SemRole::TextBox
                | SemRole::PasswordBox
                | SemRole::SearchBox
                | SemRole::SpinButton
                | SemRole::Combobox
                | SemRole::Terminal
        ) {
            return None;
        }
        Some(snap)
    }

    fn experience_node_class(&self, snap: &Arc<NodeSnapshot>) -> NodeClass {
        let entry = self.fused_entry(snap);
        let chain = ancestry(&self.dir, snap);
        let depth = chain
            .len()
            .saturating_sub(1)
            .min(usize::from(MAX_DEPTH_CLASS));
        let parent_role = chain.get(1).map_or(0, |p| {
            let e = self.fused_entry(p);
            e.sem.role.code()
        });
        let mut view = 0u8;
        if entry.name.is_some() || snap.name().is_some() || snap.value().is_some() {
            view |= 1;
        }
        if matches!(
            entry.sem.role,
            SemRole::List
                | SemRole::ListItem
                | SemRole::Table
                | SemRole::Row
                | SemRole::Cell
                | SemRole::Grid
                | SemRole::GridCell
                | SemRole::Tree
                | SemRole::TreeItem
                | SemRole::Menu
                | SemRole::Menubar
                | SemRole::MenuItem
                | SemRole::Group
                | SemRole::Navigation
                | SemRole::Main
                | SemRole::Region
                | SemRole::Form
        ) {
            view |= 2;
        }
        if snap.bounds().is_some() {
            view |= 4;
        }
        if entry.sem.role == SemRole::Code {
            view |= 8;
        }
        if view == 0 {
            view = 2;
        }
        let children = match snap.children() {
            ChildList::Known(list) => u8::try_from(list.len()).unwrap_or(u8::MAX),
            ChildList::Count(n) => u8::try_from(*n).unwrap_or(u8::MAX),
            ChildList::Unknown => 0,
        };
        NodeClass {
            role: entry.sem.role.code(),
            parent_role,
            depth: u8::try_from(depth).unwrap_or(MAX_DEPTH_CLASS),
            flags: u16::try_from(entry.sem.flags.bits() & 0xffff).unwrap_or(0),
            children,
            has_text: view & 1 != 0,
            view_mask: view & 0x1f,
            status: status_of(entry.sem.flags),
            landmark: landmark_of(entry.sem.role),
        }
    }

    /// Build an event before a command runs, only for an eligible navigation command and after
    /// the privacy gate. The caller commits it after the match (see [`Self::experience_commit`]).
    pub(crate) fn experience_prepare(
        &mut self,
        cmd: CoreCmd,
        intent: &KeyIntent,
        now: Instant,
    ) -> Option<ExpEvent> {
        if !self.experience.is_enabled() || !is_navigation_candidate(cmd as u16) {
            self.experience_channel = None;
            self.experience_chooser_rank = None;
            return None;
        }
        let chooser_override = self.experience_channel.take();
        let rank = self.experience_chooser_rank.take();
        let key = self.experience_node_key()?;
        let snap = self.experience_eligible_snapshot(key)?;
        let mode_code = mode_code_of(self.mode)?;
        let channel = chooser_override.unwrap_or_else(|| {
            if intent
                .chord
                .is_some_and(|c| c.mods.contains(Modifiers::BRAILLE))
            {
                ChannelCode::BrailleKey.code()
            } else {
                ChannelCode::Key.code()
            }
        });
        let node = self.experience_node_class(&snap);
        let prev = self.experience_last.map(|(c, _)| c);
        let dwell = self
            .experience_last
            .map_or(DwellBucket::Under250Ms, |(_, at)| {
                dwell_bucket(now.saturating_duration_since(at))
            });
        let seq = self.experience_seq.saturating_add(1);
        Some(ExpEvent {
            seq,
            day: current_day(),
            scope: self.experience.scope(),
            mode: mode_code,
            channel,
            command: cmd as u16,
            prev_command: prev,
            node,
            outcome: outcome_for(cmd, prev).code(),
            dwell: dwell.code(),
            chooser_rank: rank.map(|r| r.min(8)),
            item_class: u8::from(channel == ChannelCode::Chooser.code()),
        })
    }

    /// Record a prepared event after the command ran. No raw text or timing outside the coarse
    /// buckets is stored; the worker drains the bounded ring asynchronously.
    pub(crate) fn experience_commit(&mut self, event: Option<ExpEvent>, now: Instant) {
        let Some(event) = event else {
            return;
        };
        self.experience_seq = event.seq;
        self.experience_last = Some((event.command, now));
        self.experience_last_outcome = Some(event.outcome);
        self.experience.note_event(event);
    }

    /// `info.suggestions` (ADR-0039 §7): chooser of context navigation commands ordered by the
    /// enabled heuristic policy, baseline order when off/cold. Never triggers speech/braille on
    /// its own beyond opening the explicit chooser.
    pub(crate) fn cmd_info_suggestions(&mut self, _repeat: u8, fx: &mut ReaderEffects) {
        let base = self.mode.resume_base();
        let context = context_name_of_base(base);
        let candidates = candidate_commands(context);
        if candidates.is_empty() {
            self.say(t(M::SuggestionsEmpty), fx);
            return;
        }
        let node = self
            .experience_node_key()
            .and_then(|k| self.experience_eligible_snapshot(k))
            .map_or_else(zero_node_class, |s| self.experience_node_class(&s));
        let mode_code = mode_code_of(self.mode).unwrap_or(ModeCode::Focus.code());
        let features = ContextFeatures {
            mode: mode_code,
            role_bucket: gorca_exp::role_bucket(node.role),
            depth_bucket: gorca_exp::depth_bucket(node.depth),
            role: node.role,
            depth: node.depth,
            prev_command: self.experience_last.map(|(c, _)| CmdCode(c)),
            prev_outcome: self.experience_last_outcome,
            status: node.status,
            landmark: node.landmark,
            channel: ChannelCode::Key.code(),
            dwell: DwellBucket::Under250Ms.code(),
            item_class: 0,
            day: current_day(),
            scope: self.experience.scope(),
        };
        let baseline_ids: Vec<u16> = candidates.iter().map(|c| *c as u16).collect();
        let mut ordered = candidates.clone();
        let mut explain: Option<ExplainRecord> = None;
        let mut adaptive = false;
        // Policy chain: [model?] -> [heuristics?] -> baseline order (ADR-0039 §4). The model
        // falls back on cold start/divergence; flag-off leaves the heuristic path byte-identical.
        let codes: Vec<CmdCode> = baseline_ids.iter().map(|id| CmdCode(*id)).collect();
        let base_policy = self
            .experience
            .policy_snapshot()
            .map(HeuristicPolicy::from_shared);
        let base_pred: Option<Prediction> =
            base_policy.as_ref().and_then(|p| p.rank(&features, &codes));
        let model_pred = self.experience.model_snapshot().and_then(|model| {
            let blended = model.rank_with_base(&features, &codes, base_pred.as_ref());
            blended.map(|pred| {
                let record = model.explain_with_base(&features, &codes, base_pred.as_ref());
                (pred, record)
            })
        });
        let prediction = if let Some((pred, record)) = model_pred {
            explain = Some(record);
            Some(pred)
        } else {
            if base_policy.is_some() {
                explain = base_policy
                    .as_ref()
                    .map(|policy| policy.explain(&features, &codes));
            }
            base_pred
        };
        if explain.is_some() {
            self.experience.note_predict_query();
        }
        if let Some(pred) = prediction {
            let mut next: Vec<CoreCmd> = Vec::with_capacity(candidates.len());
            for code in &pred.order {
                if let Some(cmd) = candidates.iter().copied().find(|c| *c as u16 == code.0)
                    && !next.contains(&cmd)
                {
                    next.push(cmd);
                }
            }
            for cmd in &candidates {
                if !next.contains(cmd) {
                    next.push(*cmd);
                }
            }
            let ordered_ids: Vec<u16> = next.iter().map(|c| *c as u16).collect();
            let reason_bits = explain.as_ref().map_or(0, |record| record.reason_codes);
            adaptive = ordered_ids != baseline_ids || reason_bits & !REASON_PRIOR != 0;
            ordered = next;
        }
        // Advisory plugin quick-nav hints (ADR-0039 §3.7): only annotate an existing browse
        // suggestion with attributed provenance/hedging; never add automatic behavior.
        let mut hint_reasons: std::collections::HashMap<CoreCmd, Arc<str>> =
            std::collections::HashMap::new();
        if context == ContextName::Browse
            && let Some(b) = self.web.as_ref()
            && let crate::browse::WebMode::Browse { doc, .. } = b.mode
        {
            let hints = b.docs.hints_for(doc);
            // Fail closed: never surface a hint tied to a secret/private document node.
            let secret_srcs: std::collections::HashSet<gorca_model::SrcNodeId> = b
                .docs
                .get(doc)
                .map_or_else(std::collections::HashSet::new, |h| {
                    h.read.with(|d| {
                        d.preorder()
                            .filter_map(|id| {
                                let src = d.src_of(id)?;
                                crate::speakable::secret(d, id).then_some(src)
                            })
                            .collect()
                    })
                });
            for (node, _entries) in hints.snapshot() {
                if secret_srcs.contains(&node) {
                    continue;
                }
                let Some(entry) = hints.best_nav(node, crate::hints::HintGroup::NavQuicknavHint)
                else {
                    continue;
                };
                let crate::hints::HintValue::Nav(nav) = &entry.value else {
                    continue;
                };
                let Some(cmd) = hint_quicknav_command(nav.class_code) else {
                    continue;
                };
                let source = entry.source.split('#').next().unwrap_or(&entry.source);
                let reason: Arc<str> = Arc::from(if entry.hedged {
                    gorca_i18n::msg!(SuggestReasonHintUnverified, source = source)
                } else {
                    gorca_i18n::msg!(SuggestReasonHint, source = source)
                });
                hint_reasons.entry(cmd).or_insert(reason);
            }
        }
        let mut entries = Vec::with_capacity(ordered.len());
        for cmd in ordered {
            let reason = if adaptive {
                explain.as_ref().and_then(|record| {
                    record
                        .items
                        .iter()
                        .find(|item| item.command.0 == cmd as u16)
                        .and_then(|item| suggestion_reason_for(record, item))
                        .map(|id| Arc::<str>::from(t(id)))
                })
            } else {
                None
            };
            let reason = reason.or_else(|| hint_reasons.get(&cmd).cloned());
            entries.push(SuggestionEntry { cmd, reason });
        }
        let announce = adaptive && self.cmd.effective.report.suggestions_adaptive;
        let source = SuggestionsSource::new(context, entries, adaptive, announce);
        self.open_chooser_source(Box::new(source), fx);
    }

    /// `browse.map` (ADR-0039 §5.3, §7): explicit chooser of non-empty content-map cells in
    /// row-major order. Cold/unavailable maps request a bounded background build and fall back
    /// explicitly to the elements list; Enter jumps to the first live member via `JumpTo`.
    pub(crate) fn cmd_browse_map(&mut self, fx: &mut ReaderEffects) {
        if !self.representation.map_surface_enabled() {
            self.say(t(M::MapDisabled), fx);
            return;
        }
        if self.map.is_enabled()
            && let Some(ctx) = self.coverage_context()
        {
            let availability = self.representation_availability();
            let context = DEFAULT_CONTEXT;
            let epoch = self.representation.epoch();
            let key = self
                .representation
                .content_key(&ctx.source, epoch, availability, context);
            match self.map.lookup(&key) {
                MapLookup::Ready(snapshot) => {
                    if let Some(source) =
                        MapSource::new(&snapshot, Arc::clone(&self.dir), ctx.doc.clone())
                    {
                        self.open_map_chooser(Box::new(source), fx);
                        return;
                    }
                    self.experience.note_map_failure();
                    if self.cmd.effective.report.map_fallback {
                        self.say(t(M::MapNotUseful), fx);
                    }
                    self.elements_list(fx);
                    return;
                }
                MapLookup::Fallback(_) => {
                    if self.cmd.effective.report.map_fallback {
                        self.say(t(M::MapNotUseful), fx);
                    }
                    self.elements_list(fx);
                    return;
                }
                MapLookup::Pending => {
                    if self.cmd.effective.report.map_fallback {
                        self.say(t(M::MapFallback), fx);
                    }
                    self.elements_list(fx);
                    return;
                }
                MapLookup::Failed => {
                    self.experience.note_map_failure();
                    if self.cmd.effective.report.map_fallback {
                        self.say(t(M::MapFallback), fx);
                    }
                    self.elements_list(fx);
                    return;
                }
                MapLookup::Missing => {
                    match self.representation.related_lookup(
                        &ctx.source,
                        epoch,
                        &availability,
                        &context,
                    ) {
                        RelatedLookup::Ready(index) if index.is_content() => {
                            let _ = self.map.request(key, index);
                        }
                        RelatedLookup::Ready(_)
                        | RelatedLookup::Pending
                        | RelatedLookup::Missing
                        | RelatedLookup::Failed(_)
                        | RelatedLookup::Disabled => {
                            let _ = self.representation.related_lookup_or_request(
                                ctx.source.clone(),
                                epoch,
                                &availability,
                                &context,
                                ctx.current,
                            );
                        }
                    }
                    if self.cmd.effective.report.map_fallback {
                        self.say(t(M::MapFallback), fx);
                    }
                    self.elements_list(fx);
                    return;
                }
                MapLookup::Disabled => {}
            }
        }
        self.experience.note_map_failure();
        if self.cmd.effective.report.map_fallback {
            self.say(t(M::MapFallback), fx);
        }
        self.elements_list(fx);
    }

    /// `browse.experience_map` (ADR-0039 §4.5, §7): explicit chooser of non-empty experience-map
    /// cells with localized mode/role/command labels and counts; Enter runs the top command
    /// through the validated `RunCommand` path. Unavailable maps fall back to the elements list
    /// and never announce automatically.
    pub(crate) fn cmd_browse_experience_map(&mut self, fx: &mut ReaderEffects) {
        if !self.experience.experience_map_enabled() {
            if self.cmd.effective.report.experience_unavailable {
                self.say(t(M::ExperienceMapUnavailable), fx);
            }
            return;
        }
        if let Some(snapshot) = self.experience.map_snapshot() {
            if let Some(source) =
                crate::chooser::sources::experience_map::ExperienceMapSource::new(&snapshot)
            {
                self.open_map_chooser(Box::new(source), fx);
                return;
            }
            self.experience.note_map_failure();
            if self.cmd.effective.report.map_fallback {
                self.say(t(M::MapNotUseful), fx);
            }
            self.elements_list(fx);
            return;
        }
        if self.cmd.effective.report.map_fallback {
            self.say(t(M::MapExperienceFallback), fx);
        }
        self.elements_list(fx);
    }

    /// `experience.reset` (ADR-0039 §7): explicit command; opens a confirmation chooser for
    /// scope vs all when enabled, otherwise says experience data is unavailable.
    pub(crate) fn cmd_experience_reset(&mut self, fx: &mut ReaderEffects) {
        if !self.experience.is_enabled() {
            if self.cmd.effective.report.experience_unavailable {
                self.say(t(M::ExperienceUnavailable), fx);
            }
            return;
        }
        self.open_chooser_source(Box::new(ResetSource::new()), fx);
    }

    /// Apply a validated reset choice (0 this scope, 1 all scopes). Cancels pending work,
    /// clears the published aggregates and asks the worker to delete checkpoint(s). With a
    /// checkpoint directory, success/failure is announced only after the worker confirms it.
    pub(crate) fn apply_experience_reset(&mut self, all: bool, fx: &mut ReaderEffects) {
        self.map_on_experience_reset(fx);
        match self.experience.request_reset(all) {
            ResetDispatch::Complete => {
                self.experience_last = None;
                self.experience_last_outcome = None;
                self.experience_seq = 0;
                if self.cmd.effective.report.experience_reset {
                    self.say(
                        t(if all {
                            M::ExperienceResetDoneAll
                        } else {
                            M::ExperienceResetDone
                        }),
                        fx,
                    );
                }
            }
            ResetDispatch::Pending => {
                self.experience_last = None;
                self.experience_last_outcome = None;
                self.experience_seq = 0;
            }
            ResetDispatch::Failed => {
                self.experience_last = None;
                self.experience_last_outcome = None;
                self.experience_seq = 0;
                if self.cmd.effective.report.experience_reset {
                    self.say(t(M::ExperienceResetFailed), fx);
                }
            }
            ResetDispatch::Unavailable => {
                if self.cmd.effective.report.experience_unavailable {
                    self.say(t(M::ExperienceUnavailable), fx);
                }
            }
        }
    }

    /// Announce the worker's confirmed reset outcome under `report.experience_reset`.
    pub(crate) fn on_experience_reset(
        &mut self,
        outcome: ResetOutcome,
        all: bool,
        fx: &mut ReaderEffects,
    ) {
        if !self.cmd.effective.report.experience_reset {
            return;
        }
        match outcome {
            ResetOutcome::Complete => {
                self.say(
                    t(if all {
                        M::ExperienceResetDoneAll
                    } else {
                        M::ExperienceResetDone
                    }),
                    fx,
                );
            }
            ResetOutcome::Partial | ResetOutcome::Failed => {
                self.say(t(M::ExperienceResetFailed), fx);
            }
        }
    }

    /// Drop pending experience events on privacy revocation (ADR-0039 §6 revocation/epoch).
    pub(crate) fn experience_on_privacy_revoked(&self) {
        self.experience.clear_pending_events();
    }
}
