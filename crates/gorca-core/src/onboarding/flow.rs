// SPDX-License-Identifier: GPL-3.0-or-later
//! Reader-side onboarding flow (ADR-0012 §2.9, slice 0.9d3).
//!
//! The flow is a small state machine on top of the persisted [`Onboarding`] state: chooser pages
//! for Language, Keyboard and Speech, a "what's new" chooser, and the five-action practice with
//! spoken feedback. Every transition sends [`OnboardingRequest::Save`] to the daemon (which owns
//! atomic file I/O and the settings writer); no settings or braille default is changed without an
//! explicit choice on the chooser.

use gorca_i18n::{Lang, MsgId as M, msg, t};
use gorca_input_api::{KeyIntent, PressKind};

use super::{
    CURRENT_VERSION, Onboarding, OnboardingBoot, OnboardingNotice, OnboardingRequest,
    OnboardingState, OnboardingUpdate, PRACTICE_STEPS, PracticeAction,
};
use crate::chooser::ChooserSource;
use crate::chooser::sources::{ListEntry, ListSource};
use crate::chooser::types::{
    CatId, Category, ChooserAction, ChooserItem, ChooserTitle, TAG_ONBOARDING, tagged_key,
};
use crate::commands::{CoreCmd, DaemonRequest};
use crate::mode::{ChooserId, Mode, ModeMsg};
use crate::reader::{Reader, ReaderEffect, ReaderEffects};

/// Which onboarding flow is active in the Reader.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum OnboardingKind {
    Tutorial,
    WhatsNew,
}

/// Reader-owned onboarding state. The persisted copy lives in the daemon; this mirrors the
/// current step and choices so the flow can answer keys synchronously.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OnboardingRuntime {
    pub kind: Option<OnboardingKind>,
    pub onboarding: Onboarding,
    /// The chooser id opened for the active step, when one is open.
    pub chooser: Option<ChooserId>,
    /// An Orca import request is in flight; its answer reopens the Speech chooser.
    pub awaiting_import: bool,
}

impl OnboardingRuntime {
    /// True while a tutorial or what's-new chooser is active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.kind.is_some()
    }
}

/// Which essential action a practice chooser item or command belongs to.
const LANG_EN: u64 = 0;
const LANG_RU: u64 = 1;

const SPEECH_AUTO: u64 = 0;
const SPEECH_VOICEGO: u64 = 1;
const SPEECH_SSIP: u64 = 2;
const SPEECH_VOICE_DEFAULT: u64 = 3;
const SPEECH_SLOWER: u64 = 4;
const SPEECH_FASTER: u64 = 5;
const SPEECH_LOWER_PITCH: u64 = 6;
const SPEECH_HIGHER_PITCH: u64 = 7;
const SPEECH_QUIETER: u64 = 8;
const SPEECH_LOUDER: u64 = 9;
const SPEECH_IMPORT: u64 = 10;
const SPEECH_CONTINUE: u64 = 11;

const WHATS_NEW_BASE: u64 = 100;

impl Reader {
    /// Install the daemon's startup onboarding decision. Applied after the first settings load
    /// (in [`Self::onboarding_start_boot`]) so prompts are explicit and use the loaded catalog.
    #[must_use]
    pub fn with_onboarding_boot(mut self, boot: OnboardingBoot) -> Self {
        self.onboarding_boot = boot;
        self
    }

    /// The persisted state mirrored by the active flow (tests and `onboarding.status`).
    #[must_use]
    pub fn onboarding_state(&self) -> OnboardingState {
        self.onboarding.onboarding.state
    }

    /// True while the tutorial or what's-new chooser owns the keyboard guidance.
    #[must_use]
    pub fn onboarding_active(&self) -> bool {
        self.onboarding.is_active()
    }

    /// True when a startup onboarding decision is still waiting for the first settings load.
    #[must_use]
    pub(crate) fn onboarding_boot_ready(&self) -> bool {
        !matches!(self.onboarding_boot, OnboardingBoot::None)
    }

    /// Start the tutorial or resume it at the persisted step when the first settings snapshot
    /// arrives. A `NotStarted` state transitions to `Language` and persists that transition.
    pub(crate) fn onboarding_start_boot(&mut self, fx: &mut ReaderEffects) {
        let boot = std::mem::replace(&mut self.onboarding_boot, OnboardingBoot::None);
        match boot {
            OnboardingBoot::None => {}
            OnboardingBoot::Tutorial {
                onboarding,
                resumed,
                corrupt,
            } => {
                self.onboarding.kind = Some(OnboardingKind::Tutorial);
                self.onboarding.onboarding = onboarding;
                self.onboarding.awaiting_import = false;
                self.onboarding.chooser = None;
                if corrupt {
                    let text = t(M::OnboardingCorruptReset).to_owned();
                    self.announce(&text, fx);
                }
                let state = self.onboarding.onboarding.state;
                if state == OnboardingState::NotStarted {
                    self.onboarding.onboarding.begin_tutorial();
                    self.persist_onboarding(fx);
                }
                // `resumed` is informational; the persisted state always wins so a crash between
                // the write and the prompt resumes at the exact same step.
                let _ = resumed;
                self.open_current_step(fx);
            }
            OnboardingBoot::WhatsNew {
                onboarding,
                version,
            } => {
                self.onboarding.kind = Some(OnboardingKind::WhatsNew);
                self.onboarding.onboarding = onboarding;
                self.onboarding.chooser = None;
                self.open_whats_new_chooser(&version, fx);
            }
        }
    }

    /// Open the chooser (or practice prompt) for the current persisted step.
    fn open_current_step(&mut self, fx: &mut ReaderEffects) {
        match self.onboarding.onboarding.state {
            OnboardingState::NotStarted => {
                self.onboarding.onboarding.begin_tutorial();
                self.persist_onboarding(fx);
                self.open_language_chooser(fx);
            }
            OnboardingState::Language => self.open_language_chooser(fx),
            OnboardingState::Keyboard => self.open_keyboard_chooser(fx),
            OnboardingState::Speech => self.open_speech_chooser(fx),
            OnboardingState::Practice(step) => self.prompt_practice(step, fx),
            OnboardingState::Done | OnboardingState::Skipped => {
                self.onboarding.kind = None;
                self.onboarding.chooser = None;
            }
        }
    }

    fn open_onboarding_chooser(&mut self, source: Box<dyn ChooserSource>, fx: &mut ReaderEffects) {
        self.open_chooser_source(source, fx);
        self.onboarding.chooser = match self.mode {
            Mode::Chooser { id, .. } => Some(id),
            Mode::Focus
            | Mode::Browse { .. }
            | Mode::Review { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => None,
        };
    }

    fn close_onboarding_chooser(&mut self, fx: &mut ReaderEffects) {
        self.onboarding.chooser = None;
        if let Some(c) = self.chooser.as_mut() {
            c.close();
        }
        if matches!(self.mode, Mode::Chooser { .. }) {
            self.on_mode(ModeMsg::ChooserClose, fx);
        }
    }

    fn onboarding_list_on(title: ChooserTitle, entries: Vec<ListEntry>) -> ListSource {
        ListSource::new(
            title.clone(),
            vec![Category::new(CatId(0), title)],
            vec![entries],
        )
    }

    fn open_language_chooser(&mut self, fx: &mut ReaderEffects) {
        let entries = vec![
            ListEntry::new(
                ChooserItem::new(
                    t(M::OnboardingLanguageEn),
                    tagged_key(TAG_ONBOARDING, LANG_EN),
                ),
                [ChooserAction::Activate],
            )
            .with_search("en english language"),
            ListEntry::new(
                ChooserItem::new(
                    t(M::OnboardingLanguageRu),
                    tagged_key(TAG_ONBOARDING, LANG_RU),
                ),
                [ChooserAction::Activate],
            )
            .with_search("ru русский language"),
        ];
        let source =
            Self::onboarding_list_on(ChooserTitle::Catalog(M::OnboardingLanguageTitle), entries);
        self.open_onboarding_chooser(Box::new(source), fx);
    }

    fn keyboard_entries() -> Vec<ListEntry> {
        let mut entries = Vec::with_capacity(8);
        for preset in [gorca_config::Preset::Nvda, gorca_config::Preset::Orca] {
            for layout in [gorca_config::Layout::Desktop, gorca_config::Layout::Laptop] {
                for no_caps in [false, true] {
                    let id = (u64::from(preset == gorca_config::Preset::Orca) * 4)
                        + (u64::from(layout == gorca_config::Layout::Laptop) * 2)
                        + u64::from(no_caps);
                    let label = match (preset, layout) {
                        (gorca_config::Preset::Nvda, gorca_config::Layout::Desktop) => {
                            t(M::OnboardingKeyboardNvdaDesktop)
                        }
                        (gorca_config::Preset::Nvda, gorca_config::Layout::Laptop) => {
                            t(M::OnboardingKeyboardNvdaLaptop)
                        }
                        (gorca_config::Preset::Orca, gorca_config::Layout::Desktop) => {
                            t(M::OnboardingKeyboardOrcaDesktop)
                        }
                        (gorca_config::Preset::Orca, gorca_config::Layout::Laptop) => {
                            t(M::OnboardingKeyboardOrcaLaptop)
                        }
                    };
                    let detail = if no_caps {
                        t(M::OnboardingModifiersNoCaps)
                    } else {
                        t(M::OnboardingModifiersDefault)
                    };
                    entries.push(
                        ListEntry::new(
                            ChooserItem::new(label, tagged_key(TAG_ONBOARDING, id))
                                .with_detail(detail),
                            [ChooserAction::Activate],
                        )
                        .with_search(preset.name().to_owned() + " " + layout.name()),
                    );
                }
            }
        }
        entries
    }

    fn open_keyboard_chooser(&mut self, fx: &mut ReaderEffects) {
        let entries = Self::keyboard_entries();
        let source =
            Self::onboarding_list_on(ChooserTitle::Catalog(M::OnboardingKeyboardTitle), entries);
        self.open_onboarding_chooser(Box::new(source), fx);
    }

    fn speech_current_detail(&self) -> String {
        let c = &self.onboarding.onboarding.choices;
        msg!(
            OnboardingSpeechCurrent,
            backend = c.speech_backend.unwrap_or_default().name(),
            rate = c.speech_rate.unwrap_or(50),
            pitch = c.speech_pitch.unwrap_or(50),
            volume = c.speech_volume.unwrap_or(100)
        )
    }

    fn speech_entries(&self) -> Vec<ListEntry> {
        let entries = [
            (SPEECH_AUTO, M::OnboardingSpeechBackendAuto),
            (SPEECH_VOICEGO, M::OnboardingSpeechBackendVoicego),
            (SPEECH_SSIP, M::OnboardingSpeechBackendSsip),
            (SPEECH_VOICE_DEFAULT, M::OnboardingSpeechVoiceDefault),
            (SPEECH_SLOWER, M::OnboardingSpeechSlower),
            (SPEECH_FASTER, M::OnboardingSpeechFaster),
            (SPEECH_LOWER_PITCH, M::OnboardingSpeechLowerPitch),
            (SPEECH_HIGHER_PITCH, M::OnboardingSpeechHigherPitch),
            (SPEECH_QUIETER, M::OnboardingSpeechQuieter),
            (SPEECH_LOUDER, M::OnboardingSpeechLouder),
            (SPEECH_IMPORT, M::OnboardingSpeechImport),
            (SPEECH_CONTINUE, M::OnboardingSpeechContinue),
        ];
        entries
            .iter()
            .map(|(id, msg_id)| {
                let item = ChooserItem::new(t(*msg_id), tagged_key(TAG_ONBOARDING, *id));
                let item = if *id == SPEECH_CONTINUE {
                    item.with_detail(self.speech_current_detail())
                } else {
                    item
                };
                ListEntry::new(item, [ChooserAction::Activate])
            })
            .collect()
    }

    fn open_speech_chooser(&mut self, fx: &mut ReaderEffects) {
        let entries = self.speech_entries();
        let source =
            Self::onboarding_list_on(ChooserTitle::Catalog(M::OnboardingSpeechTitle), entries);
        self.open_onboarding_chooser(Box::new(source), fx);
    }

    fn open_whats_new_chooser(&mut self, version: &str, fx: &mut ReaderEffects) {
        let ids = [
            M::OnboardingWhatsNewItemPackages,
            M::OnboardingWhatsNewItemTakeover,
            M::OnboardingWhatsNewItemTutorial,
            M::OnboardingWhatsNewItemPreviews,
            M::OnboardingWhatsNewItemHelp,
        ];
        let entries: Vec<ListEntry> = ids
            .iter()
            .enumerate()
            .map(|(i, msg_id)| {
                ListEntry::new(
                    ChooserItem::new(
                        t(*msg_id),
                        tagged_key(
                            TAG_ONBOARDING,
                            WHATS_NEW_BASE + u64::try_from(i).unwrap_or(0),
                        ),
                    ),
                    [ChooserAction::Activate],
                )
            })
            .collect();
        let title = ChooserTitle::text(msg!(OnboardingWhatsNewTitle, version = version), None);
        let source = Self::onboarding_list_on(title, entries);
        self.open_onboarding_chooser(Box::new(source), fx);
    }

    /// Handle an item activated in an onboarding chooser. Called from `finish_chooser_action`
    /// before the normal chooser command/close path.
    pub(crate) fn onboarding_activate(&mut self, id: u64, fx: &mut ReaderEffects) {
        let Some(kind) = self.onboarding.kind else {
            return;
        };
        self.close_onboarding_chooser(fx);
        match kind {
            OnboardingKind::WhatsNew => {
                let _ = id;
                self.finish_whats_new(fx);
            }
            OnboardingKind::Tutorial => {
                let state = self.onboarding.onboarding.state;
                match state {
                    OnboardingState::Language => self.choose_language(id, fx),
                    OnboardingState::Keyboard => self.choose_keyboard(id, fx),
                    OnboardingState::Speech => self.choose_speech(id, fx),
                    OnboardingState::NotStarted
                    | OnboardingState::Practice(_)
                    | OnboardingState::Done
                    | OnboardingState::Skipped => {}
                }
            }
        }
    }

    fn choose_language(&mut self, id: u64, fx: &mut ReaderEffects) {
        let (code, lang) = match id {
            LANG_RU => ("ru", Lang::Ru),
            _ => ("en", Lang::En),
        };
        self.onboarding.onboarding.choices.language = Some(code.to_owned());
        gorca_i18n::set_language(lang);
        self.onboarding.onboarding.state = OnboardingState::Keyboard;
        self.persist_onboarding(fx);
        self.open_keyboard_chooser(fx);
    }

    fn choose_keyboard(&mut self, id: u64, fx: &mut ReaderEffects) {
        let preset = if id >= 4 {
            gorca_config::Preset::Orca
        } else {
            gorca_config::Preset::Nvda
        };
        let within = id % 4;
        let layout = if within >= 2 {
            gorca_config::Layout::Laptop
        } else {
            gorca_config::Layout::Desktop
        };
        let modifiers = if within % 2 == 1 {
            vec!["Insert".to_owned(), "KP_Insert".to_owned()]
        } else {
            vec![
                "Insert".to_owned(),
                "KP_Insert".to_owned(),
                "Caps_Lock".to_owned(),
            ]
        };
        let c = &mut self.onboarding.onboarding.choices;
        c.keyboard_preset = Some(preset);
        c.keyboard_layout = Some(layout);
        c.keyboard_modifiers = Some(modifiers);
        self.onboarding.onboarding.state = OnboardingState::Speech;
        self.persist_onboarding(fx);
        self.open_speech_chooser(fx);
    }

    fn choose_speech(&mut self, id: u64, fx: &mut ReaderEffects) {
        let c = &mut self.onboarding.onboarding.choices;
        match id {
            SPEECH_AUTO => c.speech_backend = Some(gorca_config::Backend::Auto),
            SPEECH_VOICEGO => c.speech_backend = Some(gorca_config::Backend::Voicego),
            SPEECH_SSIP => c.speech_backend = Some(gorca_config::Backend::Ssip),
            SPEECH_VOICE_DEFAULT => c.speech_voice = Some(String::new()),
            SPEECH_SLOWER => {
                c.speech_rate = Some(c.speech_rate.unwrap_or(50).saturating_sub(15));
            }
            SPEECH_FASTER => {
                c.speech_rate = Some(c.speech_rate.unwrap_or(50).saturating_add(15).min(100));
            }
            SPEECH_LOWER_PITCH => {
                c.speech_pitch = Some(c.speech_pitch.unwrap_or(50).saturating_sub(15));
            }
            SPEECH_HIGHER_PITCH => {
                c.speech_pitch = Some(c.speech_pitch.unwrap_or(50).saturating_add(15).min(100));
            }
            SPEECH_QUIETER => {
                c.speech_volume = Some(c.speech_volume.unwrap_or(100).saturating_sub(15));
            }
            SPEECH_LOUDER => {
                c.speech_volume = Some(c.speech_volume.unwrap_or(100).saturating_add(15).min(100));
            }
            SPEECH_IMPORT => {
                self.onboarding.awaiting_import = true;
                fx.push(ReaderEffect::Daemon(DaemonRequest::Onboarding(
                    OnboardingRequest::ImportOrca,
                )));
                return;
            }
            SPEECH_CONTINUE => {
                self.onboarding.onboarding.state = OnboardingState::Practice(0);
                self.persist_onboarding(fx);
                self.prompt_practice(0, fx);
                return;
            }
            _ => return,
        }
        self.persist_onboarding(fx);
        let feedback = self.speech_current_detail();
        self.announce(&feedback, fx);
        self.open_speech_chooser(fx);
    }

    fn finish_whats_new(&mut self, fx: &mut ReaderEffects) {
        self.close_onboarding_chooser(fx);
        self.onboarding.onboarding.mark_version(CURRENT_VERSION);
        self.onboarding.kind = None;
        self.persist_onboarding(fx);
        let text = t(M::OnboardingWhatsNewClosed).to_owned();
        self.announce(&text, fx);
    }

    /// Escape (or a chooser cancel) during onboarding: one spoken confirmation, `Skipped`
    /// persisted for the tutorial or `last_version` for "what's new".
    pub(crate) fn onboarding_skip(&mut self, fx: &mut ReaderEffects) -> bool {
        match self.onboarding.kind {
            None => false,
            Some(OnboardingKind::Tutorial) => {
                self.close_onboarding_chooser(fx);
                self.onboarding.onboarding.skip(CURRENT_VERSION);
                self.onboarding.kind = None;
                self.onboarding.awaiting_import = false;
                self.persist_onboarding(fx);
                let text = t(M::OnboardingSkipped).to_owned();
                self.announce(&text, fx);
                true
            }
            Some(OnboardingKind::WhatsNew) => {
                self.finish_whats_new(fx);
                true
            }
        }
    }

    fn persist_onboarding(&self, fx: &mut ReaderEffects) {
        let update = OnboardingUpdate::from(&self.onboarding.onboarding);
        fx.push(ReaderEffect::Daemon(DaemonRequest::Onboarding(
            OnboardingRequest::Save(Box::new(update)),
        )));
    }

    fn prompt_practice(&mut self, step: u8, fx: &mut ReaderEffects) {
        let prompt = Self::practice_prompt(step);
        self.announce(&prompt, fx);
    }

    fn practice_prompt(step: u8) -> String {
        let msg_id = match step {
            0 => M::OnboardingPracticeStep1,
            1 => M::OnboardingPracticeStep2,
            2 => M::OnboardingPracticeStep3,
            3 => M::OnboardingPracticeStep4,
            _ => M::OnboardingPracticeStep5,
        };
        t(msg_id).to_owned()
    }

    /// The practice step the command satisfies, if any.
    fn practice_action_matches(action: PracticeAction, cmd: CoreCmd) -> bool {
        match action {
            PracticeAction::ReadFocus => matches!(
                cmd,
                CoreCmd::InfoWhereAmI
                    | CoreCmd::InfoCurrentLine
                    | CoreCmd::InfoReadWindow
                    | CoreCmd::InfoSelection
                    | CoreCmd::InfoFormatting
                    | CoreCmd::InfoWindowTitle
            ),
            PracticeAction::ReviewCursor => matches!(
                cmd,
                CoreCmd::ReviewPrevLine
                    | CoreCmd::ReviewCurLine
                    | CoreCmd::ReviewNextLine
                    | CoreCmd::ReviewPrevWord
                    | CoreCmd::ReviewCurWord
                    | CoreCmd::ReviewNextWord
                    | CoreCmd::ReviewPrevChar
                    | CoreCmd::ReviewCurChar
                    | CoreCmd::ReviewNextChar
                    | CoreCmd::ReviewPrevPage
                    | CoreCmd::ReviewNextPage
                    | CoreCmd::ReviewTop
                    | CoreCmd::ReviewBottom
                    | CoreCmd::ReviewStartOfLine
                    | CoreCmd::ReviewEndOfLine
                    | CoreCmd::ReviewAbove
                    | CoreCmd::ReviewBelow
                    | CoreCmd::ReviewWhere
            ),
            PracticeAction::ElementsList => matches!(
                cmd,
                CoreCmd::BrowseElementsList
                    | CoreCmd::InputCommandList
                    | CoreCmd::SpeechHistoryList
                    | CoreCmd::NotificationsList
                    | CoreCmd::FindHistoryList
            ),
            PracticeAction::WhereAmI => matches!(cmd, CoreCmd::InfoWhereAmI),
            PracticeAction::HelpCommands => matches!(cmd, CoreCmd::InputCommandList),
        }
    }

    /// Called at the end of `run_command` for every core command. Advances the practice step
    /// with spoken feedback when the command is the one the current step teaches.
    pub(crate) fn onboarding_on_command(&mut self, cmd: CoreCmd, fx: &mut ReaderEffects) {
        if self.onboarding.kind != Some(OnboardingKind::Tutorial) {
            return;
        }
        let Some(step) = self.onboarding.onboarding.state.practice_step() else {
            return;
        };
        let action = PracticeAction::for_step(step);
        if !Self::practice_action_matches(action, cmd) {
            return;
        }
        // Practice commands such as the elements list open a chooser; close it so the next
        // prompt can be answered and Escape keeps its one-key skip meaning.
        if matches!(self.mode, Mode::Chooser { .. }) {
            self.onboarding.chooser = None;
            if let Some(c) = self.chooser.as_mut() {
                c.close();
            }
            self.on_mode(ModeMsg::ChooserClose, fx);
        }
        let feedback = t(M::OnboardingPracticeCorrect).to_owned();
        if step + 1 >= PRACTICE_STEPS {
            self.onboarding.onboarding.finish(CURRENT_VERSION);
            self.onboarding.kind = None;
            self.persist_onboarding(fx);
            let text = msg!(OnboardingPracticeDone, feedback = feedback.as_str());
            self.announce(&text, fx);
        } else {
            let next = step + 1;
            self.onboarding.onboarding.state = OnboardingState::Practice(next);
            self.persist_onboarding(fx);
            let prompt = Self::practice_prompt(next);
            let text = msg!(
                OnboardingPracticeNext,
                feedback = feedback.as_str(),
                prompt = prompt.as_str()
            );
            self.announce(&text, fx);
        }
    }

    /// Handle Escape at the top of `on_key`: consumed while an onboarding chooser or the
    /// tutorial's own practice/focus step is active. An unrelated chooser or a prompt keeps
    /// Escape for its own cancel so the tutorial never swallows a prompt's Escape.
    pub(crate) fn onboarding_on_escape(
        &mut self,
        intent: &KeyIntent,
        fx: &mut ReaderEffects,
    ) -> bool {
        if !self.onboarding.is_active() {
            return false;
        }
        if intent.kind != PressKind::Press || !intent.event.pressed || intent.event.keysym != 0xff1b
        {
            return false;
        }
        let owns_escape = match self.mode {
            Mode::Chooser { id, .. } => self.onboarding.chooser == Some(id),
            Mode::Focus => self.onboarding.kind == Some(OnboardingKind::Tutorial),
            Mode::Browse { .. }
            | Mode::Review { .. }
            | Mode::Prompt { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Map { .. } => false,
        };
        if !owns_escape {
            return false;
        }
        self.onboarding_skip(fx)
    }

    /// Handle a daemon answer for an onboarding request.
    pub(crate) fn on_onboarding_notice(
        &mut self,
        notice: OnboardingNotice,
        fx: &mut ReaderEffects,
    ) {
        match notice {
            OnboardingNotice::SaveFailed => {
                if self.onboarding.is_active() {
                    let text = t(M::OnboardingSaveFailed).to_owned();
                    self.announce(&text, fx);
                }
            }
            OnboardingNotice::ImportDone { summary, error } => {
                self.onboarding.awaiting_import = false;
                if self.onboarding.kind != Some(OnboardingKind::Tutorial) {
                    return;
                }
                match (summary, error) {
                    (Some(summary), _) => {
                        let text = summary.to_string();
                        self.announce(&text, fx);
                    }
                    (None, Some(error)) if !error.trim().is_empty() => {
                        let text = msg!(OnboardingImportFailedDetail, reason = error.trim());
                        self.announce(&text, fx);
                    }
                    (None, _) => {
                        let text = t(M::OnboardingImportFailed).to_owned();
                        self.announce(&text, fx);
                    }
                }
                if self.onboarding.kind == Some(OnboardingKind::Tutorial)
                    && self.onboarding.onboarding.state == OnboardingState::Speech
                {
                    self.open_speech_chooser(fx);
                }
            }
        }
    }

    /// `onboarding.start`: restart the tutorial from Language.
    pub(crate) fn cmd_onboarding_start(&mut self, fx: &mut ReaderEffects) {
        if self.safe_mode_active() {
            let text = t(M::OnboardingUnavailableSafeMode).to_owned();
            self.announce(&text, fx);
            return;
        }
        self.close_onboarding_chooser(fx);
        self.onboarding.kind = Some(OnboardingKind::Tutorial);
        self.onboarding.awaiting_import = false;
        self.onboarding.onboarding.begin_tutorial();
        self.persist_onboarding(fx);
        self.open_language_chooser(fx);
    }

    /// `onboarding.reset`: reset to NotStarted, clear choices, keep the import marker.
    pub(crate) fn cmd_onboarding_reset(&mut self, fx: &mut ReaderEffects) {
        if self.safe_mode_active() {
            let text = t(M::OnboardingUnavailableSafeMode).to_owned();
            self.announce(&text, fx);
            return;
        }
        self.close_onboarding_chooser(fx);
        self.onboarding.kind = None;
        self.onboarding.awaiting_import = false;
        self.onboarding.onboarding.reset();
        self.persist_onboarding(fx);
        let text = t(M::OnboardingResetDone).to_owned();
        self.announce(&text, fx);
    }

    /// `onboarding.status`: report the current step.
    pub(crate) fn cmd_onboarding_status(&mut self, fx: &mut ReaderEffects) {
        let state = self.onboarding.onboarding.state.name();
        let text = msg!(OnboardingStatusLine, state = state);
        self.announce(&text, fx);
    }
}
