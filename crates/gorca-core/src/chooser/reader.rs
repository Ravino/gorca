// SPDX-License-Identifier: GPL-3.0-or-later
//! Reader integration of the chooser and prompt engines (ADR-0034).
//!
//! Everything here is synchronous and allocation-aware: opening a source, coalesced navigation,
//! Entry filter characters, prompt edits and echo, actions after the mode closes, and the
//! `info.where_am_i` summary. The Reader never awaits a source.

use std::sync::Arc;

use gorca_config::PositionReport;
use gorca_i18n::{MsgId as M, msg, t};
use gorca_input_api::{CmdId, EntryKey, KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind};

use super::present::{EntryText, ListReport, present_entry};
use super::sources::commands::CommandListSource;
use super::sources::history::{FindHistorySource, SpeechHistorySource, record_query};
use super::types::{
    ChooserEffect, ChooserListenerHandle, ChooserPageListener, ChooserPageMsg, ItemKey,
    TAG_COMMAND, TAG_EXPERIENCE_RESET, TAG_FIND_HISTORY, TAG_MAP_SOURCE, TAG_SPEECH_HISTORY,
    key_tag,
};
use super::{Chooser, ChooserEvent, ChooserNav, ChooserPhase, ChooserSource};
use crate::commands::CoreCmd;
use crate::map::MapChoice;
use crate::mode::{ChooserId, Mode, ModeId, ModeMsg, PromptId, PromptKind};
use crate::present::{key_echo, key_echo_spoken};
use crate::prompt::{PROMPT_HISTORY_CAP, PromptEdit, PromptState, prompt_title};
use crate::reader::{Reader, ReaderEffect, ReaderEffects};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum ChooserTag {
    None,
    Coverage,
    Related,
    Map,
}

impl Reader {
    /// Where asynchronous chooser pages are delivered (the runtime's channel).
    #[must_use]
    pub fn with_chooser_listener(mut self, listener: Arc<dyn ChooserPageListener>) -> Self {
        self.chooser_listener = Some(ChooserListenerHandle::new(listener));
        self
    }

    fn next_chooser_id(&mut self) -> ChooserId {
        self.next_modal = self.next_modal.saturating_add(1);
        ChooserId(self.next_modal)
    }

    fn next_prompt_id(&mut self) -> PromptId {
        self.next_modal = self.next_modal.saturating_add(1);
        PromptId(self.next_modal)
    }

    /// Open a chooser over `source` (ADR-0034 §2.1, MD-1/MD-5). From learn mode the chooser
    /// replaces learn mode with learn's own resume; from pass-through nothing opens.
    pub(crate) fn open_chooser_source(
        &mut self,
        source: Box<dyn ChooserSource>,
        fx: &mut ReaderEffects,
    ) {
        self.open_chooser_tagged(source, fx, ChooserTag::None);
    }

    fn open_chooser_tagged(
        &mut self,
        source: Box<dyn ChooserSource>,
        fx: &mut ReaderEffects,
        tag: ChooserTag,
    ) {
        self.coverage_chooser = None;
        self.related_chooser = None;
        self.map_chooser = None;
        if matches!(self.mode, Mode::PassThrough { .. }) {
            return;
        }
        let id = self.next_chooser_id();
        let (engine, events) = Chooser::open(
            id,
            source,
            self.chooser_listener
                .as_ref()
                .map(ChooserListenerHandle::arc),
        );
        self.on_mode(ModeMsg::OpenChooser { id }, fx);
        if !matches!(self.mode, Mode::Chooser { id: current, .. } if current == id) {
            return;
        }
        let closed_empty = engine.phase() == ChooserPhase::Closed;
        self.chooser = Some(engine);
        // Tag before the initial events so an immediately empty coverage/related chooser says
        // its own boundary ("no coverage items"/"no related content"), not generic "no matches".
        match tag {
            ChooserTag::None => {}
            ChooserTag::Coverage => self.coverage_chooser = Some(id),
            ChooserTag::Related => self.related_chooser = Some(id),
            ChooserTag::Map => self.map_chooser = Some(id),
        }
        self.after_chooser_events(events, fx);
        if closed_empty && matches!(self.mode, Mode::Chooser { .. }) {
            self.on_mode(ModeMsg::ChooserClose, fx);
        } else if !matches!(tag, ChooserTag::None) {
            self.arm_preview_deadline(fx);
        }
    }

    /// Open the scope-coverage chooser and remember its id so a worker reply can retry its
    /// pending first page and its boundary errors get coverage wording.
    pub(crate) fn open_coverage_chooser(
        &mut self,
        source: Box<dyn ChooserSource>,
        fx: &mut ReaderEffects,
    ) {
        self.open_chooser_tagged(source, fx, ChooserTag::Coverage);
    }

    /// Open the related chooser and remember its id for pending-page retries and disclosures.
    pub(crate) fn open_related_chooser(
        &mut self,
        source: Box<dyn ChooserSource>,
        fx: &mut ReaderEffects,
    ) {
        self.open_chooser_tagged(source, fx, ChooserTag::Related);
    }

    /// Open the content-map chooser and remember its id so privacy revocation can close it.
    pub(crate) fn open_map_chooser(
        &mut self,
        source: Box<dyn ChooserSource>,
        fx: &mut ReaderEffects,
    ) {
        self.open_chooser_tagged(source, fx, ChooserTag::Map);
    }

    /// Register a named chooser source factory (native extensions and the extension port).
    pub fn register_chooser_source<F>(&mut self, name: &str, factory: F)
    where
        F: Fn() -> Box<dyn ChooserSource> + Send + Sync + 'static,
    {
        self.chooser_registry.register(name, factory);
    }

    /// Remove a named chooser source (for example when its extension unloads).
    pub fn remove_chooser_source(&mut self, name: &str) -> bool {
        self.chooser_registry.remove(name)
    }

    /// Open the command list over the current resume context (IH-2).
    pub(crate) fn open_command_list(&mut self, fx: &mut ReaderEffects) {
        let base = self.mode.resume_base();
        let keymap = self.cmd.links.as_ref().map(|l| l.keymap.load_full());
        let source = CommandListSource::new(base, keymap.as_deref());
        self.open_chooser_source(Box::new(source), fx);
    }

    pub(crate) fn open_speech_history(&mut self, fx: &mut ReaderEffects) {
        // A history command's own output is not recorded: opening the list must not change it.
        self.cmd.quick.no_history = true;
        let entries = self.cmd.quick.history.chooser_entries();
        if entries.is_empty() {
            self.say(t(M::HistoryEmpty), fx);
            return;
        }
        self.open_chooser_source(Box::new(SpeechHistorySource::new(&entries)), fx);
    }

    pub(crate) fn open_find_history(&mut self, fx: &mut ReaderEffects) {
        self.cmd.quick.no_history = true;
        if self.find_history.is_empty() {
            self.say(t(M::FindHistoryEmpty), fx);
            return;
        }
        let source = FindHistorySource::new(&self.find_history);
        self.open_chooser_source(Box::new(source), fx);
    }

    pub(crate) fn open_notifications_list(&mut self, fx: &mut ReaderEffects) {
        match self.chooser_registry.open("notifications") {
            Some(source) => self.open_chooser_source(source, fx),
            None => self.say(t(M::ChooserSourceUnavailable), fx),
        }
    }

    /// Open a prompt (ADR-0034 §2.5); `PromptKind::Find` is the find provider's entry.
    pub(crate) fn open_prompt_kind(&mut self, kind: PromptKind, fx: &mut ReaderEffects) {
        if matches!(self.mode, Mode::PassThrough { .. }) {
            return;
        }
        let id = self.next_prompt_id();
        let history = match kind {
            PromptKind::Find => self.find_history.clone(),
        };
        let prompt = PromptState::new(id, kind, &history);
        self.on_mode(ModeMsg::OpenPrompt { id, kind }, fx);
        if matches!(self.mode, Mode::Prompt { id: current, .. } if current == id) {
            self.prompt = Some(prompt);
            self.say(t(prompt_title(kind)), fx);
            self.braille_prompt(fx);
        }
    }

    /// Entry key: filter text in Chooser, prompt text in Prompt (MD-8).
    pub(crate) fn on_entry(&mut self, key: EntryKey, fx: &mut ReaderEffects) {
        match &self.mode {
            Mode::Chooser { .. } => {
                let events = self
                    .chooser
                    .as_mut()
                    .map(|c| c.push_filter_char(key.unichar))
                    .unwrap_or_default();
                self.after_chooser_events(events, fx);
            }
            Mode::Prompt { .. } => {
                let edit = self
                    .prompt
                    .as_mut()
                    .map(|p| p.insert_char(key.unichar))
                    .unwrap_or_default();
                self.after_prompt_edit(edit, fx);
            }
            Mode::Focus
            | Mode::Browse { .. }
            | Mode::Review { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Map { .. } => {}
        }
    }

    pub(crate) fn chooser_nav(&mut self, nav: ChooserNav, fx: &mut ReaderEffects) {
        let events = self
            .chooser
            .as_mut()
            .map(|c| c.navigate(nav))
            .unwrap_or_default();
        self.after_chooser_events(events, fx);
    }

    pub(crate) fn chooser_backspace(&mut self, fx: &mut ReaderEffects) {
        let events = self
            .chooser
            .as_mut()
            .map(Chooser::backspace_filter)
            .unwrap_or_default();
        self.after_chooser_events(events, fx);
    }

    pub(crate) fn chooser_delete_word(&mut self, fx: &mut ReaderEffects) {
        let events = self
            .chooser
            .as_mut()
            .map(Chooser::delete_word_filter)
            .unwrap_or_default();
        self.after_chooser_events(events, fx);
    }

    pub(crate) fn chooser_clear_filter(&mut self, fx: &mut ReaderEffects) {
        let events = self
            .chooser
            .as_mut()
            .map(Chooser::clear_filter)
            .unwrap_or_default();
        self.after_chooser_events(events, fx);
    }

    /// Validate and run the current item's action; an invalid item keeps the chooser open.
    pub(crate) fn chooser_activate(&mut self, secondary: bool, fx: &mut ReaderEffects) {
        // VS-8: the first activation (secondary) of a destructive virtual button from the
        // elements list keeps the chooser open so the same activation confirms it.
        let keep_open = secondary
            && self
                .chooser
                .as_ref()
                .and_then(|c| c.current_item())
                .is_some_and(|item| match item.key {
                    ItemKey::Doc { doc, node } => self.vact_button_arms_confirmation(doc, node),
                    ItemKey::Node(_) | ItemKey::Opaque(_) => false,
                });
        let event = self.chooser.as_mut().and_then(|c| {
            if keep_open {
                c.activate_preview(secondary)
            } else {
                c.activate(secondary)
            }
        });
        if let Some(ev) = event {
            self.after_chooser_events(vec![ev], fx);
        }
    }

    pub(crate) fn chooser_cancel(&mut self, fx: &mut ReaderEffects) {
        if self.onboarding.kind.is_some() && self.onboarding.chooser.is_some() {
            let _ = self.onboarding_skip(fx);
            return;
        }
        self.coverage_chooser = None;
        self.related_chooser = None;
        self.map_chooser = None;
        if let Some(c) = self.chooser.as_mut() {
            c.close();
        }
        if matches!(self.mode, Mode::Chooser { .. }) {
            self.on_mode(ModeMsg::ChooserClose, fx);
        }
    }

    /// An asynchronous page answer (the Reader only sees this message shape).
    /// Close the coverage chooser mode if it is still open.
    pub(crate) fn close_coverage_chooser(&mut self, fx: &mut ReaderEffects) {
        self.coverage_chooser = None;
        if matches!(self.mode, Mode::Chooser { .. }) {
            self.on_mode(ModeMsg::ChooserClose, fx);
        }
    }

    /// Close the related chooser mode if it is still open.
    pub(crate) fn close_related_chooser(&mut self, fx: &mut ReaderEffects) {
        self.related_chooser = None;
        if matches!(self.mode, Mode::Chooser { .. }) {
            self.on_mode(ModeMsg::ChooserClose, fx);
        }
    }

    pub(crate) fn on_chooser_page(&mut self, msg: ChooserPageMsg, fx: &mut ReaderEffects) {
        let events = self
            .chooser
            .as_mut()
            .map(|c| c.on_page(msg))
            .unwrap_or_default();
        self.after_chooser_events(events, fx);
    }

    /// Emit the latest coalesced held-move presentation once the mailbox is drained.
    pub(crate) fn flush_chooser_pending(&mut self, fx: &mut ReaderEffects) {
        let event = self
            .chooser
            .as_mut()
            .and_then(Chooser::take_pending_present);
        if let Some(ev) = event {
            self.after_chooser_events(vec![ev], fx);
        }
    }

    pub(crate) fn after_chooser_events(
        &mut self,
        events: Vec<ChooserEvent>,
        fx: &mut ReaderEffects,
    ) {
        let coverage = self
            .coverage_chooser
            .is_some_and(|id| self.chooser.as_ref().is_some_and(|c| c.id() == id))
            || (self.coverage_chooser.is_some()
                && self
                    .chooser
                    .as_ref()
                    .is_some_and(|c| c.phase() == ChooserPhase::Closed));
        let related = self
            .related_chooser
            .is_some_and(|id| self.chooser.as_ref().is_some_and(|c| c.id() == id))
            || (self.related_chooser.is_some()
                && self
                    .chooser
                    .as_ref()
                    .is_some_and(|c| c.phase() == ChooserPhase::Closed));
        for ev in events {
            match ev {
                ChooserEvent::Present {
                    title,
                    refined,
                    status,
                } => self.emit_chooser_present(title, refined, status, fx),
                ChooserEvent::NoMatches => {
                    if related {
                        self.say_preview_boundary(gorca_i18n::MsgId::RelatedNoContent, fx);
                        self.close_related_chooser(fx);
                    } else if coverage {
                        self.say_preview_boundary(gorca_i18n::MsgId::CoverageNoItems, fx);
                        self.close_coverage_chooser(fx);
                    } else {
                        self.say(t(M::ChooserNoMatches), fx);
                    }
                }
                ChooserEvent::SourceUnavailable(_) => {
                    if related {
                        self.say_preview_boundary(gorca_i18n::MsgId::RelatedUnavailable, fx);
                        self.close_related_chooser(fx);
                    } else if coverage {
                        self.say_preview_boundary(gorca_i18n::MsgId::CoverageUnavailable, fx);
                        self.close_coverage_chooser(fx);
                    } else {
                        self.say(t(M::ChooserSourceUnavailable), fx);
                    }
                }
                ChooserEvent::ItemUnavailable => {
                    self.say(t(M::ChooserItemUnavailable), fx);
                }
                ChooserEvent::Action {
                    action,
                    item,
                    secondary,
                    effects,
                } => self.finish_chooser_action(action, &item, secondary, effects, fx),
            }
        }
    }

    pub(crate) fn list_report(&self) -> ListReport {
        let r = &self.cmd.effective.report;
        ListReport {
            position: !matches!(r.position, PositionReport::Off),
            descriptions: true,
            heading_levels: true,
            links_visited: true,
            list_item_count: r.list_item_count,
        }
    }

    fn emit_chooser_present(
        &mut self,
        title: bool,
        refined: bool,
        status: bool,
        fx: &mut ReaderEffects,
    ) {
        let Some(engine) = self.chooser.as_ref() else {
            return;
        };
        if engine.phase() == ChooserPhase::Closed {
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
        // A refined page is the first answer of the background key build: it announces the
        // match count even when the caller did not set the generic status flag.
        let show_status = (status || refined) && self.cmd.effective.report.chooser_status;
        let title_text = if title {
            // The status line already names the category when it is shown; the title then names
            // the source (the elements list says "elements list ... headings, 3 items").
            let chosen = if multi_category && !show_status {
                category_title
                    .clone()
                    .unwrap_or_else(|| source_title.clone())
            } else {
                source_title.clone()
            };
            Some(chosen.rendered(lang))
        } else {
            None
        };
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
        let report = self.list_report();
        let presentation = present_entry(
            &item,
            position,
            report,
            &EntryText {
                title: title_text,
                status: status_text,
            },
            lang,
            self.cmd.effective.browse.description_pause,
        );
        let id = self.utt_id();
        if item.state.secret_stripped {
            // The item's utterance is sensitive under the same question as any secret node:
            // speech history, the viewer, repeat and copy refuse its text.
            self.text.sensitive_utt = Some(id);
        }
        let utterance = presentation.utterance(id, self.epoch.current());
        fx.push(ReaderEffect::Speak(crate::SpeechIntent { utterance }));
        self.braille_chooser(&presentation.ir, item.state.secret_stripped, fx);
    }

    fn finish_chooser_action(
        &mut self,
        action: super::ChooserAction,
        item: &super::ChooserItem,
        secondary: bool,
        effects: Vec<ChooserEffect>,
        fx: &mut ReaderEffects,
    ) {
        if let Some((tag, id)) = key_tag(item.key)
            && tag == super::types::TAG_ONBOARDING
            && !secondary
            && let Some(current) = self
                .chooser
                .as_ref()
                .map(super::Chooser::id)
                .filter(|id| Some(*id) == self.onboarding.chooser)
        {
            let _ = current;
            self.onboarding_activate(id, fx);
            return;
        }
        let chooser_rank = self
            .chooser
            .as_ref()
            .and_then(|c| c.position().0)
            .map(|at| u8::try_from(at.saturating_sub(1)).unwrap_or(u8::MAX));
        let effect_runs_command = effects
            .iter()
            .any(|e| matches!(e, ChooserEffect::RunCommand { .. }));
        if matches!(action, super::ChooserAction::RunCommand) || effect_runs_command {
            self.experience_channel = Some(gorca_layer::ChannelCode::Chooser.code());
            self.experience_chooser_rank = chooser_rank;
        }
        // VS-8: a destructive virtual button activated from the elements list keeps the chooser
        // open on its first press so the same gesture (another Enter on the same item) confirms
        // it; the second press closes the chooser and runs the action.
        let keep_open = matches!(action, super::ChooserAction::Activate)
            && match item.key {
                ItemKey::Doc { doc, node } => self.vact_button_arms_confirmation(doc, node),
                ItemKey::Node(_) | ItemKey::Opaque(_) => false,
            };
        if !keep_open && matches!(self.mode, Mode::Chooser { .. }) {
            self.coverage_chooser = None;
            self.related_chooser = None;
            self.map_chooser = None;
            self.on_mode(ModeMsg::ChooserActivate { secondary }, fx);
        }
        self.apply_chooser_effects(effects, fx);
        match action {
            super::ChooserAction::RunCommand => {
                let Some((tag, id)) = key_tag(item.key) else {
                    return;
                };
                if tag != TAG_COMMAND {
                    return;
                }
                let Ok(id) = u32::try_from(id) else {
                    return;
                };
                let Some(cmd) = CoreCmd::from_id(CmdId(id)) else {
                    return;
                };
                if secondary {
                    self.say(cmd.spec().help_text(), fx);
                } else if effect_runs_command {
                    // The suggestion source already ran the validated command through
                    // `ChooserEffect::RunCommand`; do not run it twice.
                } else if self.chooser_command_allowed(cmd) {
                    self.dispatch_command(cmd, fx);
                } else {
                    self.say(t(M::ChooserItemUnavailable), fx);
                }
            }
            super::ChooserAction::Activate => {
                if let ItemKey::Doc { doc, node } = item.key {
                    self.elements_activate(doc, node, fx);
                    return;
                }
                let Some((tag, id)) = key_tag(item.key) else {
                    return;
                };
                match tag {
                    TAG_SPEECH_HISTORY => {
                        // Enter copies the whole entry through the one clipboard queue (M15).
                        self.copy_text_to_clipboard(item.label.as_ref(), fx);
                    }
                    TAG_FIND_HISTORY => {
                        // Enter reruns the query from the current surface (ADR-0034 §2.5).
                        let query = item.label.to_string();
                        self.last_find_query = Some(query.clone());
                        self.find_start(query, crate::find::FindDir::Forward, true, fx);
                    }
                    TAG_EXPERIENCE_RESET => {
                        self.apply_experience_reset(id == 1, fx);
                    }
                    TAG_MAP_SOURCE => match id {
                        0 => self.cmd_map_open_source(MapChoice::Content, fx),
                        1 => self.cmd_map_open_source(MapChoice::Experience, fx),
                        _ => {}
                    },
                    _ => {}
                }
            }
            super::ChooserAction::Move => {
                if let ItemKey::Doc { doc, node } = item.key {
                    self.elements_move(doc, node, fx);
                }
            }
            super::ChooserAction::CopyText
            | super::ChooserAction::ActivateSecondary
            | super::ChooserAction::ExtEffect(_)
            | super::ChooserAction::None => {}
        }
    }

    /// Execute data effects a chooser source returned after its validated action. A move resolves
    /// the notification's application/window in the live mirror; a gone target is dropped.
    pub(crate) fn apply_chooser_effects(
        &mut self,
        effects: Vec<ChooserEffect>,
        fx: &mut ReaderEffects,
    ) {
        use gorca_model::Lookup;
        for effect in effects {
            match effect {
                ChooserEffect::MoveTo { app, window } => {
                    let live_window =
                        window.filter(|k| matches!(self.dir.lookup(*k), Lookup::Hit(_)));
                    let target = live_window.or_else(|| self.dir.find_app_root(&app));
                    if let Some(node) = target {
                        let req = crate::review::NavReqId(self.review.id());
                        fx.push(ReaderEffect::ReviewAct {
                            req,
                            act: gorca_connector_api::ActionReq::Focus { node },
                        });
                    }
                }
                ChooserEffect::CopyText(text) => {
                    // Extension and source copy text goes through the same queue, never straight
                    // to the sink (ADR-0034 §2.6 S-6).
                    self.copy_text_to_clipboard(&text, fx);
                }
                ChooserEffect::Speak(text) => self.say(&text, fx),
                ChooserEffect::RunCommand { command } => {
                    if let Some(cmd) = CoreCmd::from_id(command)
                        && self.chooser_command_allowed(cmd)
                    {
                        self.dispatch_command(cmd, fx);
                    } else {
                        self.say(t(M::ChooserItemUnavailable), fx);
                    }
                }
                ChooserEffect::JumpTo { target } => {
                    if self.review_jump_to(target, crate::review::JumpReason::Graph, fx) {
                        self.speak_jump_destination(target.node, fx);
                    }
                }
            }
        }
    }

    /// A chooser command runs only when the closed table says it is implemented and allowed in
    /// the resume context (ADR-0039 §7 command-table/context validation).
    fn chooser_command_allowed(&self, cmd: CoreCmd) -> bool {
        let context = crate::experience::context_name_of_base(self.mode.resume_base());
        cmd.is_implemented() && cmd.spec().contexts.allows(context)
    }

    fn dispatch_command(&mut self, cmd: CoreCmd, fx: &mut ReaderEffects) {
        let intent = KeyIntent {
            event: KeyEvent {
                keycode: 0,
                keysym: 0,
                unichar: 0,
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            kind: PressKind::Press,
            class: KeyClass::Command(cmd.id()),
            repeat: 1,
            chord: None,
            epoch: self.epoch.current(),
            at: self.now,
        };
        self.run_command(cmd.id(), &intent, self.now, fx);
    }

    /// `info.where_am_i` in Chooser: the chooser status, bypassing the list (ADR-0034 §2.2).
    pub(crate) fn chooser_where_am_i(&mut self, fx: &mut ReaderEffects) -> bool {
        let Some(engine) = self.chooser.as_ref() else {
            return false;
        };
        let summary = engine.summary();
        let lang = gorca_i18n::language();
        let title = summary.title.rendered(lang);
        let mut parts: Vec<String> = Vec::new();
        match &summary.category {
            Some(cat) => {
                let cat = cat.rendered(lang);
                parts.push(msg!(
                    ChooserStatusTitle,
                    title = title.as_ref(),
                    category = cat.as_ref()
                ));
            }
            None => parts.push(title.to_string()),
        }
        if let Some(at) = summary.index {
            let pos = match summary.total {
                Some(of) => msg!(InfoPosition, at = at, of = of),
                None => msg!(PositionNoTotal, at = at),
            };
            parts.push(pos);
        }
        if let Some(filter) = &summary.filter {
            parts.push(msg!(ChooserStatusFilter, filter = filter.as_str()));
        }
        if summary.no_matches {
            parts.push(t(M::ChooserNoMatches).to_owned());
        }
        self.say(&parts.join(", "), fx);
        true
    }

    // ---- prompt -------------------------------------------------------------------------

    fn prompt_edit<F>(&mut self, f: F, fx: &mut ReaderEffects)
    where
        F: FnOnce(&mut PromptState) -> PromptEdit,
    {
        let edit = self.prompt.as_mut().map(f).unwrap_or_default();
        self.after_prompt_edit(edit, fx);
    }

    pub(crate) fn prompt_history_prev(&mut self, fx: &mut ReaderEffects) {
        self.prompt_edit(PromptState::history_prev, fx);
    }

    pub(crate) fn prompt_history_next(&mut self, fx: &mut ReaderEffects) {
        self.prompt_edit(PromptState::history_next, fx);
    }

    pub(crate) fn prompt_cursor_left(&mut self, fx: &mut ReaderEffects) {
        self.prompt_edit(PromptState::cursor_left, fx);
    }

    pub(crate) fn prompt_cursor_right(&mut self, fx: &mut ReaderEffects) {
        self.prompt_edit(PromptState::cursor_right, fx);
    }

    pub(crate) fn prompt_cursor_home(&mut self, fx: &mut ReaderEffects) {
        self.prompt_edit(PromptState::cursor_home, fx);
    }

    pub(crate) fn prompt_cursor_end(&mut self, fx: &mut ReaderEffects) {
        self.prompt_edit(PromptState::cursor_end, fx);
    }

    pub(crate) fn prompt_backspace(&mut self, fx: &mut ReaderEffects) {
        self.prompt_edit(PromptState::backspace, fx);
    }

    pub(crate) fn prompt_delete_char(&mut self, fx: &mut ReaderEffects) {
        self.prompt_edit(PromptState::delete_char, fx);
    }

    pub(crate) fn prompt_delete_word(&mut self, fx: &mut ReaderEffects) {
        self.prompt_edit(PromptState::delete_word, fx);
    }

    pub(crate) fn prompt_clear_line(&mut self, fx: &mut ReaderEffects) {
        self.prompt_edit(PromptState::clear_line, fx);
    }

    fn after_prompt_edit(&mut self, edit: PromptEdit, fx: &mut ReaderEffects) {
        self.braille_prompt(fx);
        if let Some(line) = edit.recalled {
            // History recall speaks the whole line, not a per-character echo.
            self.say(&line, fx);
            return;
        }
        if !self.cmd.effective.echo.typed_characters {
            return;
        }
        if let Some(inserted) = edit.inserted {
            self.echo_prompt_text(&inserted, true, fx);
        }
        if let Some(removed) = edit.removed {
            self.echo_prompt_text(&removed, false, fx);
        }
    }

    fn echo_prompt_text(&mut self, text: &str, typed: bool, fx: &mut ReaderEffects) {
        if text.is_empty() {
            return;
        }
        let single = text.chars().count() == 1;
        let said = if single {
            key_echo_spoken(text, &self.text.verbalizer, &self.char_opts())
        } else {
            text.to_owned()
        };
        let id = self.utt_id();
        let mut u = key_echo(&said, id, self.epoch.current());
        if single {
            self.mark_capital(&mut u);
        }
        let _ = typed;
        self.cmd.quick.echo_ids.push(id);
        fx.push(ReaderEffect::Speak(crate::SpeechIntent { utterance: u }));
    }

    /// Return/KP_Enter in Prompt: empty submit is ignored; a query closes and is recorded.
    pub(crate) fn submit_prompt(&mut self, fx: &mut ReaderEffects) {
        let Some(query) = self.prompt.as_mut().and_then(PromptState::submit) else {
            return;
        };
        record_query(&mut self.find_history, &query, PROMPT_HISTORY_CAP);
        if matches!(self.mode, Mode::Prompt { .. }) {
            self.on_mode(ModeMsg::PromptSubmit, fx);
        }
        self.find_submit(query, fx);
    }

    pub(crate) fn cancel_prompt(&mut self, fx: &mut ReaderEffects) {
        if let Some(p) = self.prompt.as_mut() {
            p.cancel();
        }
        if matches!(self.mode, Mode::Prompt { .. }) {
            self.on_mode(ModeMsg::PromptCancel, fx);
        }
    }

    // ---- mode transition side effects ----------------------------------------------------

    /// Called by `on_mode_epoch` after the mode step: drop the closed engine and announce an
    /// abort governed by the report flags (ADR-0034 §2.1, §2.2, §2.8).
    pub(crate) fn modal_after_mode(&mut self, old: Mode, msg: ModeMsg, fx: &mut ReaderEffects) {
        let old_chooser = match old {
            Mode::Chooser { id, .. } => Some(id),
            Mode::Focus
            | Mode::Browse { .. }
            | Mode::Review { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => None,
        };
        if old_chooser.is_some()
            && !matches!(self.mode, Mode::Chooser { id, .. } if Some(id) == old_chooser)
            && let Some(mut engine) = self.chooser.take()
        {
            engine.close();
        }
        let old_prompt = match old {
            Mode::Prompt { id, .. } => Some(id),
            Mode::Focus
            | Mode::Browse { .. }
            | Mode::Review { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Map { .. } => None,
        };
        if old_prompt.is_some()
            && !matches!(self.mode, Mode::Prompt { id, .. } if Some(id) == old_prompt)
        {
            self.prompt = None;
        }
        if let ModeMsg::Abort { id, reason } = msg {
            let matched = match (old_chooser, old_prompt, id) {
                (Some(cid), _, ModeId::Chooser(target)) => cid == target,
                (_, Some(pid), ModeId::Prompt(target)) => pid == target,
                _ => false,
            };
            if !matched {
                return;
            }
            match reason {
                crate::mode::AbortReason::Idle => {
                    if self.cmd.effective.report.chooser_timeout {
                        self.say(t(M::ChooserClosedInactive), fx);
                    }
                }
                crate::mode::AbortReason::SurfaceGone => {
                    self.say(t(M::ChooserClosedSurfaceGone), fx);
                }
                crate::mode::AbortReason::SourceGone => {
                    self.say(t(M::ChooserSourceUnavailable), fx);
                }
                crate::mode::AbortReason::Stall => {}
            }
        }
    }
}
