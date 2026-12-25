// SPDX-License-Identifier: GPL-3.0-or-later
//! Command execution (ADR-0005 6): Reader messages that yield speech intents and effects.
//!
//! Every handler is synchronous and bounded. IPC-backed answers (`info.where_am_i`,
//! `info.window_title`, `debug.node_info`) read the mirror and, on a miss, emit one Interactive
//! fetch and finish on the reply (CR-3).

use gorca_i18n::{MsgId as M, msg, t};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_config::Confirmations;
use gorca_config::profiles::ProfileMode;
use gorca_input_api::{CmdId, KeyIntent, PressKind, is_modifier_keysym, spoken_key_name};
use gorca_mirror::fill::{DemandOutcome, DemandWhy};
use gorca_model::{Epoch, Lookup, NodeKey, NodeSnapshot, Prio, PropMask};
use gorca_output_api::{LangVoice, VoiceSetup};
use gorca_rt::BudgetClass;
use gorca_speech::{DictScope, LangPlan, TextRuntime, TextSnapshot, dict::CompiledLayer};

use super::info;
use super::profiles::Change;
use super::state::{
    ConfigRequest, ControlMsg, DaemonRequest, DiagNotice, InputNotice, LoadCause, LoadedSettings,
    PendingInfo, PendingKind, PluginNotice, Ring, SaveResult, SettingsMsg, SpeechCtl,
    StartupNotice,
};
use super::table::CoreCmd;
use crate::SpeechIntent;
use crate::focus::FocusState;
use crate::mode::{Mode, ModeMsg, PassScope};
use crate::present::message;
use crate::reader::{Reader, ReaderEffect, ReaderEffects};
use crate::text::caret::Spell;
use crate::text::{line_spell_for, spell_for};
use gorca_text::caret::Say;

/// How long pass-next-key waits for the key (ADR-0005 5.3).
pub const PASS_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the first `gorca.quit` press waits for its confirmation. Independent of
/// `keyboard.multi_press_ms`: the spoken prompt alone takes ~1.3-2 s, so a 500 ms window made
/// the spoken confirmation unusable and the second press had to be a blind double-tap.
pub const QUIT_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);
/// Large ring steps are this many small ones.
const LARGE_STEP: u8 = 4;

/// Most parent links `info.window_title` follows by fetch when the mirror lacks the ancestry.
const MAX_TITLE_HOPS: u8 = 48;

impl Reader {
    /// Speak `text` now: interrupts, at the current epoch (E-4), survives nothing else.
    pub(crate) fn say(&mut self, text: &str, fx: &mut ReaderEffects) {
        let id = self.utt_id();
        let mut u = message(text, id, self.epoch.current());
        u.prio = Prio::Interrupt;
        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
    }

    /// Speak a short notice behind what is being said, without cutting it.
    pub(crate) fn say_queued(&mut self, text: &str, fx: &mut ReaderEffects) {
        let id = self.utt_id();
        let mut u = message(text, id, self.epoch.current());
        u.prio = Prio::Message;
        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
        self.braille_notice_text(text, fx);
    }

    /// Speak text that holds what an application said (a window title, a node description):
    /// its symbols are named by the punctuation level on the way to the lane.
    pub(crate) fn say_app(&mut self, text: &str, fx: &mut ReaderEffects) {
        let id = self.utt_id();
        let mut u = message(text, id, self.epoch.current());
        u.prio = Prio::Interrupt;
        for s in &mut u.segments {
            s.kind = gorca_model::SegmentKind::Text;
        }
        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
    }

    /// Speak a notice that no key caused: it must not be cancelled by the next focus change.
    pub(crate) fn announce(&mut self, text: &str, fx: &mut ReaderEffects) {
        let id = self.utt_id();
        let mut u = message(text, id, self.epoch.current());
        u.survives_focus_change = true;
        fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
        self.braille_notice_text(text, fx);
    }

    fn brief(&self) -> bool {
        self.cmd.effective.verbosity.confirmations == Confirmations::Brief
    }

    /// A confirmation: the full sentence, or only its short form with `confirmations = "brief"`.
    fn confirm(&mut self, full: &str, brief: &str, fx: &mut ReaderEffects) {
        let text = if self.brief() { brief } else { full };
        self.say(text, fx);
        self.braille_notice_text(text, fx);
    }

    /// A confirmation that also says where the change went ("for Firefox"), when it is worth
    /// saying (PE-3).
    pub(crate) fn confirm_noted(
        &mut self,
        full: &str,
        brief: &str,
        note: &str,
        fx: &mut ReaderEffects,
    ) {
        let text = if self.brief() { brief } else { full };
        if note.is_empty() {
            self.say(text, fx);
            self.braille_notice_text(text, fx);
        } else {
            let both = msg!(ConfirmNoted, text = text, note = note);
            self.say(&both, fx);
            self.braille_notice_text(&both, fx);
        }
    }

    /// An extension command: queued to the host's worker, never run here (the Reader must not
    /// wait for an extension). The answer arrives as `BackgroundMsg::ExtSay`.
    fn run_ext_command(&mut self, cmd: CmdId) {
        let Some(spec) = crate::ExtCommands::installed().and_then(|e| e.get(cmd)) else {
            return;
        };
        let Some(node) = self.current_node() else {
            return;
        };
        if let Some(app) = self.ext.as_ref().and_then(|s| s.for_app(node.app)) {
            app.command(&spec.ext, spec.local);
        }
    }

    pub(crate) fn run_command(
        &mut self,
        cmd: CmdId,
        intent: &KeyIntent,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        let Some(c) = CoreCmd::from_id(cmd) else {
            self.run_ext_command(cmd);
            return;
        };
        // Any other command cancels a pending quit confirmation: a later single press must ask
        // again rather than quit on the strength of an old prompt.
        if c != CoreCmd::GorcaQuit {
            self.cmd.quit_deadline = None;
        }
        let rep = intent.repeat.max(1);
        // PK-7: a key of the active pass set that still reached a command (Mutter had not applied
        // the new grab set yet) is counted; it runs as it would without the plugin.
        self.note_pass_race(&intent.event);
        // Sleep mode: the focused application owns its keys and gorca stays silent, except for
        // the toggle (and quit, so a sleeping reader can still be ended).
        if self.sleeping_now() && !matches!(c, CoreCmd::InputSleepToggle | CoreCmd::GorcaQuit) {
            return;
        }
        let experience_event = self.experience_prepare(c, intent, now);
        match c {
            CoreCmd::SpeechStop => {
                // The input lane advanced the epoch on the Control press: speech is already
                // cancelled. A pending answer for the old epoch is abandoned.
                self.cmd.pending = None;
                self.review_text_say_all_abort();
            }
            CoreCmd::SpeechPauseToggle => {
                self.cmd.paused = !self.cmd.paused;
                fx.push(ReaderEffect::SpeechCtl(if self.cmd.paused {
                    SpeechCtl::Pause
                } else {
                    SpeechCtl::Resume
                }));
            }
            CoreCmd::SpeechModeCycle => {
                if self.cmd.speech_on {
                    // Spoken before muting, so the user hears that it happened.
                    self.say(t(M::SpeechOff), fx);
                    self.cmd.speech_on = false;
                    fx.push(ReaderEffect::SpeechCtl(SpeechCtl::Mute(true)));
                } else {
                    self.cmd.speech_on = true;
                    fx.push(ReaderEffect::SpeechCtl(SpeechCtl::Mute(false)));
                    self.say(t(M::SpeechOn), fx);
                }
            }
            CoreCmd::SpeechRepeatLast => match self.cmd.last_spoken.clone() {
                Some(u) => {
                    let id = self.utt_id();
                    let mut u = u;
                    u.id = id;
                    u.epoch = self.epoch.current();
                    u.prio = Prio::Interrupt;
                    u.survives_focus_change = false;
                    fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
                }
                None => self.say(t(M::NothingToRepeat), fx),
            },
            CoreCmd::SpeechHistoryPrev => self.history_step(true, fx),
            CoreCmd::SpeechHistoryNext => self.history_step(false, fx),
            CoreCmd::ProfilesSaveGlobal => self.profiles_save_global(rep, fx),
            CoreCmd::ProfilesCycle => self.profiles_cycle(fx),
            CoreCmd::ProfilesToggleEnabled => self.profiles_toggle_enabled(fx),
            CoreCmd::ProfilesEditTargetCycle => self.profiles_edit_target_cycle(fx),
            CoreCmd::ProfilesAnnounce => self.profiles_announce(rep, fx),
            CoreCmd::ProfilesSuspend => self.profiles_suspend(fx),
            CoreCmd::BrowseSaveModeDefault => self.browse_save_mode_default(fx),
            CoreCmd::InputSleepToggle => self.sleep_toggle(fx),
            CoreCmd::InputProfileToggle => self.profile_toggle(fx),
            CoreCmd::InfoBattery => {
                fx.push(ReaderEffect::Desktop(
                    crate::present::DesktopEffect::Battery {
                        epoch: self.epoch.current(),
                    },
                ));
            }
            CoreCmd::InfoClipboard => self.info_clipboard(rep, fx),
            CoreCmd::SpeechCopyLast => self.speech_copy_last(fx),
            CoreCmd::SpeechRingNext => {
                self.cmd.ring = self.cmd.ring.next();
                self.say_ring(fx);
            }
            CoreCmd::SpeechRingPrev => {
                self.cmd.ring = self.cmd.ring.prev();
                self.say_ring(fx);
            }
            CoreCmd::SpeechRingInc => self.step_ring(self.cmd.ring, 1, fx),
            CoreCmd::SpeechRingDec => self.step_ring(self.cmd.ring, -1, fx),
            CoreCmd::SpeechRingIncLarge => self.step_ring(self.cmd.ring, i16::from(LARGE_STEP), fx),
            CoreCmd::SpeechRingDecLarge => {
                self.step_ring(self.cmd.ring, -i16::from(LARGE_STEP), fx);
            }
            CoreCmd::SpeechRateUp => self.step_ring(Ring::Rate, 1, fx),
            CoreCmd::SpeechRateDown => self.step_ring(Ring::Rate, -1, fx),
            CoreCmd::SpeechPitchUp => self.step_ring(Ring::Pitch, 1, fx),
            CoreCmd::SpeechPitchDown => self.step_ring(Ring::Pitch, -1, fx),
            CoreCmd::SpeechVolumeUp => self.step_ring(Ring::Volume, 1, fx),
            CoreCmd::SpeechVolumeDown => self.step_ring(Ring::Volume, -1, fx),
            CoreCmd::InfoWhereAmI => {
                if !self.chooser_where_am_i(fx) {
                    self.ask_node(PendingKind::WhereAmI, rep, fx);
                }
            }
            CoreCmd::InfoWindowTitle => self.ask_node(PendingKind::WindowTitle, rep, fx),
            CoreCmd::InfoFocusShortcut => self.ask_node(PendingKind::FocusShortcut, rep, fx),
            CoreCmd::InfoLinkDestination => self.ask_node(PendingKind::LinkDestination, rep, fx),
            CoreCmd::InfoDetails => self.ask_node(PendingKind::Details, rep, fx),
            CoreCmd::GorcaQuit => self.quit_cmd(rep, now, fx),
            CoreCmd::DebugNodeInfo | CoreCmd::DebugAppInfo => {
                self.ask_node(PendingKind::NodeInfo, rep, fx);
            }
            CoreCmd::DebugExplainLast => self.explain_last(fx),
            CoreCmd::InfoTimeDate => {
                let t = self.cmd.clock.now();
                let text = if rep >= 2 {
                    info::date_text(t)
                } else {
                    info::time_text(t, self.cmd.clock_24h)
                };
                self.say(&text, fx);
                self.braille_info_text(&text, fx);
            }
            CoreCmd::EchoTypedCharsToggle => {
                let v = !self.cmd.effective.echo.typed_characters;
                if let Some(note) = self.apply_change(&Change::TypedChars(v), fx) {
                    self.toggled(M::CmdTypedCharsOn, M::CmdTypedCharsOff, v, &note, fx);
                }
            }
            CoreCmd::EchoTypedWordsToggle => {
                let v = !self.cmd.effective.echo.typed_words;
                if let Some(note) = self.apply_change(&Change::TypedWords(v), fx) {
                    self.toggled(M::CmdTypedWordsOn, M::CmdTypedWordsOff, v, &note, fx);
                }
            }
            CoreCmd::EchoCommandKeysToggle => {
                let v = !self.cmd.effective.echo.command_keys;
                if let Some(note) = self.apply_change(&Change::CommandKeys(v), fx) {
                    self.toggled(M::CmdCommandKeysOn, M::CmdCommandKeysOff, v, &note, fx);
                }
            }
            CoreCmd::ReportPositionCycle => {
                let v = self.cmd.effective.report.position.cycled();
                let Some(note) = self.apply_change(&Change::ReportPosition(v), fx) else {
                    return;
                };
                self.cmd.republish();
                let (full, word) = match v {
                    gorca_config::PositionReport::Off => (M::CmdPositionOff, M::StateOff),
                    gorca_config::PositionReport::Focus => {
                        (M::CmdPositionFocus, M::PositionWordFocus)
                    }
                    gorca_config::PositionReport::Always => {
                        (M::CmdPositionAlways, M::PositionWordAlways)
                    }
                };
                self.confirm_noted(t(full), t(word), &note, fx);
            }
            CoreCmd::ReportListItemCountToggle => {
                let v = !self.cmd.effective.report.list_item_count;
                if let Some(note) = self.apply_change(&Change::ListItemCount(v), fx) {
                    self.toggled(M::CmdListCountOn, M::CmdListCountOff, v, &note, fx);
                }
            }
            CoreCmd::ReportRestartToggle => {
                let v = self.cmd.effective.report.restart.cycled();
                let Some(note) = self.apply_change(&Change::ReportRestart(v), fx) else {
                    return;
                };
                self.cmd.republish();
                let (full, word) = match v {
                    gorca_config::RestartReport::Off => {
                        (M::ReportRestartOff, M::ReportRestartValueOff)
                    }
                    gorca_config::RestartReport::Once => {
                        (M::ReportRestartOnce, M::ReportRestartValueOnce)
                    }
                    gorca_config::RestartReport::Always => {
                        (M::ReportRestartAlways, M::ReportRestartValueAlways)
                    }
                };
                self.confirm_noted(t(full), t(word), &note, fx);
            }
            CoreCmd::ReportSafeModeToggle => {
                let v = !self.cmd.effective.report.safe_mode;
                if let Some(note) = self.apply_change(&Change::ReportSafeMode(v), fx) {
                    self.toggled(M::ReportSafeModeOn, M::ReportSafeModeOff, v, &note, fx);
                }
            }
            CoreCmd::ReportDiagnosticsToggle => {
                let v = !self.cmd.effective.report.diagnostics;
                if let Some(note) = self.apply_change(&Change::ReportDiagnostics(v), fx) {
                    self.toggled(
                        M::ReportDiagnosticsOn,
                        M::ReportDiagnosticsOff,
                        v,
                        &note,
                        fx,
                    );
                }
            }
            CoreCmd::SpeechDictionariesToggle => {
                let v = !self.cmd.effective.speech.dictionaries;
                if let Some(note) = self.apply_change(&Change::Dictionaries(v), fx) {
                    self.cmd.republish();
                    self.cmd.text_runtime_dirty = true;
                    self.rebuild_text_runtime();
                    self.toggled(M::DictionariesOn, M::DictionariesOff, v, &note, fx);
                }
            }
            CoreCmd::ReportIndentationCycle => {
                let v = self.cmd.effective.report.indentation.cycled();
                let Some(note) = self.apply_change(&Change::ReportIndentation(v), fx) else {
                    return;
                };
                self.cmd.republish();
                let full = match v {
                    gorca_config::IndentationReport::Off => M::ReportIndentationOff,
                    gorca_config::IndentationReport::Speech => M::ReportIndentationSpeech,
                    gorca_config::IndentationReport::Tones => M::ReportIndentationTones,
                    gorca_config::IndentationReport::Both => M::ReportIndentationBoth,
                };
                self.confirm_noted(t(full), t(full), &note, fx);
            }
            CoreCmd::ReportProgressCycle => {
                let v = self.cmd.effective.report.progress.cycled();
                let Some(note) = self.apply_change(&Change::ReportProgress(v), fx) else {
                    return;
                };
                self.cmd.republish();
                let full = match v {
                    gorca_config::ProgressReport::Off => M::ReportProgressOff,
                    gorca_config::ProgressReport::Speech => M::ReportProgressSpeech,
                    gorca_config::ProgressReport::Tone => M::ReportProgressTone,
                    gorca_config::ProgressReport::Both => M::ReportProgressBoth,
                };
                self.confirm_noted(t(full), t(full), &note, fx);
            }
            CoreCmd::ReportActionsHintCycle => {
                let v = self.cmd.effective.report.actions_hint.cycled();
                let Some(note) = self.apply_change(&Change::ActionsHint(v), fx) else {
                    return;
                };
                self.cmd.republish();
                let word = match v {
                    gorca_config::ActionsHint::Word => M::CmdActionsHintWord,
                    gorca_config::ActionsHint::Cue => M::CmdActionsHintCue,
                    gorca_config::ActionsHint::Off => M::CmdActionsHintOff,
                };
                self.confirm_noted(t(word), t(word), &note, fx);
            }
            CoreCmd::ReportVirtualButtonsToggle => {
                let v = !self.cmd.effective.report.virtual_buttons;
                let Some(note) = self.apply_change(&Change::VirtualButtons(v), fx) else {
                    return;
                };
                self.cmd.republish();
                self.toggled(
                    M::CmdVirtualButtonsOn,
                    M::CmdVirtualButtonsOff,
                    v,
                    &note,
                    fx,
                );
            }
            CoreCmd::ReportSyntheticStructureToggle => {
                let before = self.cmd.effective.report.synthetic_structure;
                let v = !before;
                let Some(note) = self.apply_change(&Change::SyntheticStructure(v), fx) else {
                    return;
                };
                self.cmd.republish();
                if self.cmd.effective.report.synthetic_structure != before {
                    self.sync_synthetic_structure();
                }
                self.toggled(
                    M::CmdSyntheticStructureOn,
                    M::CmdSyntheticStructureOff,
                    v,
                    &note,
                    fx,
                );
            }
            CoreCmd::VactionsMenu => {
                self.vactions_menu_open(fx);
            }
            CoreCmd::VactionsPrimary => {
                self.vactions_primary(fx);
            }
            CoreCmd::SessionSaveDiagnostics => {
                fx.push(ReaderEffect::Daemon(DaemonRequest::SaveDiagnostics));
            }
            CoreCmd::SessionSafeModeOff => {
                // The chord is documented as "leave safe mode": outside safe mode it is a no-op
                // (no false announcement, no restart, no clearing of the failure window).
                if self.safe_mode_active() {
                    if self.cmd.effective.report.safe_mode {
                        self.announce(t(M::SafeModeLeave), fx);
                    }
                    fx.push(ReaderEffect::Daemon(DaemonRequest::LeaveSafeMode));
                }
            }
            CoreCmd::VerbosityCycle => {
                let v = self.cmd.effective.verbosity.level.next();
                let Some(note) = self.apply_change(&Change::Verbosity(v), fx) else {
                    return;
                };
                self.cmd.republish();
                let name = match v {
                    gorca_config::Verbosity::Brief => t(M::VerbosityBrief),
                    gorca_config::Verbosity::Normal => t(M::VerbosityNormal),
                    gorca_config::Verbosity::Verbose => t(M::VerbosityVerbose),
                };
                self.confirm_noted(&msg!(VerbosityConfirm, name = name), name, &note, fx);
            }
            CoreCmd::InputLearnModeToggle => {
                if matches!(self.mode, Mode::InputHelp { .. }) {
                    // ADR-0034 2.1: pressing the learn command again inside learn mode opens
                    // the command list, ending learn mode and keeping its resume.
                    self.open_command_list(fx);
                } else {
                    self.on_mode(ModeMsg::ToggleInputHelp, fx);
                    self.confirm(t(M::LearnOn), t(M::LearnOnBrief), fx);
                }
            }
            CoreCmd::InputPassNextKey => {
                self.on_mode(ModeMsg::StartPassThrough(PassScope::OneKey), fx);
                if matches!(self.mode, Mode::PassThrough { .. }) {
                    self.cmd.pass_deadline = Some(now + PASS_TIMEOUT);
                    fx.push(ReaderEffect::ArmTimer(now + PASS_TIMEOUT));
                    self.confirm(t(M::PassNext), t(M::PassNextBrief), fx);
                }
            }
            CoreCmd::TextSayAll => self.say_all_start(intent.epoch, fx),
            CoreCmd::InfoSelection => self.text_say_selection(intent.epoch, fx),
            CoreCmd::InfoFormatting => self.text_say_formatting(intent.epoch, fx),
            CoreCmd::TextSayChar => self.text_say_unit(Say::Char, Spell::No, intent.epoch, fx),
            CoreCmd::TextSayWord => self.text_say_unit(Say::Word, Spell::No, intent.epoch, fx),
            CoreCmd::TextSayLine => self.text_say_unit(Say::Line, Spell::No, intent.epoch, fx),
            CoreCmd::TextSpellChar => {
                self.text_say_unit(Say::Char, spell_for(rep), intent.epoch, fx);
            }
            CoreCmd::TextSpellWord => {
                self.text_say_unit(Say::Word, spell_for(rep), intent.epoch, fx);
            }
            CoreCmd::TextSpellLine => {
                self.text_say_unit(Say::Line, spell_for(rep), intent.epoch, fx);
            }
            CoreCmd::InfoCurrentLine => {
                self.text_say_unit(Say::Line, line_spell_for(rep), intent.epoch, fx);
            }
            CoreCmd::SpeechPunctuationCycle => {
                let v = self.cmd.effective.speech.punctuation.next();
                let Some(note) = self.apply_change(&Change::Punctuation(v), fx) else {
                    return;
                };
                self.cmd.republish();
                // Said in the speech language, with the level named as the symbol table does.
                let table = gorca_speech::SymbolTable::of(gorca_speech::Lang::from_code(
                    &self.cmd.effective.speech.language,
                ));
                let rank = match v {
                    gorca_config::Punct::None => 0,
                    gorca_config::Punct::Some => 1,
                    gorca_config::Punct::Most => 2,
                    gorca_config::Punct::All => 3,
                };
                let (full, brief) = (
                    table.level_confirmation(rank, false),
                    table.level_confirmation(rank, true),
                );
                self.confirm_noted(&full, &brief, &note, fx);
            }
            CoreCmd::SettingsOpen => {
                fx.push(ReaderEffect::Daemon(DaemonRequest::OpenSettings));
                self.announce(t(M::SettingsOpened), fx);
            }
            CoreCmd::SettingsReload => fx.push(ReaderEffect::Config(ConfigRequest::Reload)),
            CoreCmd::SettingsSave => {
                if self.cmd.newer_schema {
                    self.say(t(M::SettingsNotSavedNewer), fx);
                } else if self.cmd.profiles.is_some() {
                    self.profiles_save(fx);
                } else {
                    fx.push(ReaderEffect::Config(ConfigRequest::Save(
                        self.cmd.overlay.clone(),
                    )));
                }
            }
            CoreCmd::SettingsReportProblems => {
                let n = self.cmd.problems.len();
                if n == 0 {
                    self.say(t(M::SettingsNoProblems), fx);
                } else {
                    let mut text = msg!(SettingsProblems, n = n);
                    for p in self.cmd.problems.iter().take(5) {
                        text.push_str(". ");
                        text.push_str(p);
                    }
                    self.say(&text, fx);
                }
            }
            CoreCmd::ObjectCurrent
            | CoreCmd::ObjectParent
            | CoreCmd::ObjectFirstChild
            | CoreCmd::ObjectNext
            | CoreCmd::ObjectPrev
            | CoreCmd::ObjectNextInFlow
            | CoreCmd::ObjectPrevInFlow
            | CoreCmd::ReviewPrevLine
            | CoreCmd::ReviewCurLine
            | CoreCmd::ReviewNextLine
            | CoreCmd::ReviewPrevWord
            | CoreCmd::ReviewCurWord
            | CoreCmd::ReviewNextWord
            | CoreCmd::ReviewPrevChar
            | CoreCmd::ReviewCurChar
            | CoreCmd::ReviewNextChar
            | CoreCmd::ReviewTop
            | CoreCmd::ReviewBottom
            | CoreCmd::ReviewStartOfLine
            | CoreCmd::ReviewEndOfLine
            | CoreCmd::ReviewModeNext
            | CoreCmd::ReviewModePrev
            | CoreCmd::ReviewToFocus
            | CoreCmd::ReviewMoveFocus
            | CoreCmd::ReviewActivate
            | CoreCmd::ReviewToggle
            | CoreCmd::ReviewSimpleToggle
            | CoreCmd::ReviewFocusFollowsToggle
            | CoreCmd::ReviewCaretFollowsToggle
            | CoreCmd::ReviewPrevPage
            | CoreCmd::ReviewNextPage
            | CoreCmd::ReviewSayAll
            | CoreCmd::ReviewStartOfSelection
            | CoreCmd::ReviewEndOfSelection
            | CoreCmd::ReviewCopyMark
            | CoreCmd::ReviewToMark
            | CoreCmd::ReviewCopy
            | CoreCmd::ReviewAbove
            | CoreCmd::ReviewBelow
            | CoreCmd::ReviewWhere
            | CoreCmd::ReviewNextSurface
            | CoreCmd::ReviewPrevSurface
            | CoreCmd::InfoReadWindow
            | CoreCmd::InfoCaretWhere
            | CoreCmd::InfoStatusBar => self.review_command(c, rep, now, fx),
            CoreCmd::BrowseToggle
            | CoreCmd::BrowseActivate
            | CoreCmd::BrowseEscape
            | CoreCmd::BrowseCursorNextLine
            | CoreCmd::BrowseCursorPrevLine
            | CoreCmd::BrowseCursorNextChar
            | CoreCmd::BrowseCursorPrevChar
            | CoreCmd::BrowseCursorNextWord
            | CoreCmd::BrowseCursorPrevWord
            | CoreCmd::BrowseCursorLineStart
            | CoreCmd::BrowseCursorLineEnd
            | CoreCmd::BrowseCursorTop
            | CoreCmd::BrowseCursorBottom
            | CoreCmd::BrowseCursorPageUp
            | CoreCmd::BrowseCursorPageDown
            | CoreCmd::QuicknavNextHeading
            | CoreCmd::QuicknavPrevHeading
            | CoreCmd::QuicknavNextHeading1
            | CoreCmd::QuicknavNextHeading2
            | CoreCmd::QuicknavNextHeading3
            | CoreCmd::QuicknavNextHeading4
            | CoreCmd::QuicknavNextHeading5
            | CoreCmd::QuicknavNextHeading6
            | CoreCmd::QuicknavPrevHeading1
            | CoreCmd::QuicknavPrevHeading2
            | CoreCmd::QuicknavPrevHeading3
            | CoreCmd::QuicknavPrevHeading4
            | CoreCmd::QuicknavPrevHeading5
            | CoreCmd::QuicknavPrevHeading6
            | CoreCmd::QuicknavNextLink
            | CoreCmd::QuicknavNextVisited
            | CoreCmd::QuicknavNextUnvisited
            | CoreCmd::QuicknavNextFormField
            | CoreCmd::QuicknavNextList
            | CoreCmd::QuicknavNextListItem
            | CoreCmd::QuicknavNextButton
            | CoreCmd::QuicknavNextEdit
            | CoreCmd::QuicknavNextSeparator
            | CoreCmd::QuicknavNextRadio
            | CoreCmd::QuicknavNextCombobox
            | CoreCmd::QuicknavNextCheckbox
            | CoreCmd::QuicknavNextGraphic
            | CoreCmd::QuicknavNextBlockquote
            | CoreCmd::QuicknavNextLandmark
            | CoreCmd::QuicknavNextEmbedded
            | CoreCmd::QuicknavNextTable
            | CoreCmd::QuicknavPrevLink
            | CoreCmd::QuicknavPrevVisited
            | CoreCmd::QuicknavPrevUnvisited
            | CoreCmd::QuicknavPrevFormField
            | CoreCmd::QuicknavPrevList
            | CoreCmd::QuicknavPrevListItem
            | CoreCmd::QuicknavPrevButton
            | CoreCmd::QuicknavPrevEdit
            | CoreCmd::QuicknavPrevSeparator
            | CoreCmd::QuicknavPrevRadio
            | CoreCmd::QuicknavPrevCombobox
            | CoreCmd::QuicknavPrevCheckbox
            | CoreCmd::QuicknavPrevGraphic
            | CoreCmd::QuicknavPrevBlockquote
            | CoreCmd::QuicknavPrevLandmark
            | CoreCmd::QuicknavPrevEmbedded
            | CoreCmd::QuicknavPrevTable
            | CoreCmd::QuicknavNextFrame
            | CoreCmd::QuicknavPrevFrame
            | CoreCmd::QuicknavNextArticle
            | CoreCmd::TableNextRow
            | CoreCmd::TablePrevRow
            | CoreCmd::TableNextColumn
            | CoreCmd::TablePrevColumn
            | CoreCmd::TableFirstRow
            | CoreCmd::TableLastRow
            | CoreCmd::TableFirstColumn
            | CoreCmd::TableLastColumn
            | CoreCmd::TableSayRow
            | CoreCmd::TableSayColumn
            | CoreCmd::TableSayAllRow
            | CoreCmd::TableSayAllColumn
            | CoreCmd::BrowseContainerStart
            | CoreCmd::BrowseContainerEnd
            | CoreCmd::BrowseSingleLetterToggle
            | CoreCmd::QuicknavNextNotLinkBlock
            | CoreCmd::QuicknavPrevNotLinkBlock
            | CoreCmd::QuicknavNextAnnotation
            | CoreCmd::QuicknavPrevAnnotation
            | CoreCmd::QuicknavNextError
            | CoreCmd::QuicknavPrevError
            | CoreCmd::QuicknavNextParagraph
            | CoreCmd::QuicknavPrevParagraph
            | CoreCmd::QuicknavNextClickable
            | CoreCmd::QuicknavPrevClickable
            | CoreCmd::BrowseSelectNextChar
            | CoreCmd::BrowseSelectPrevChar
            | CoreCmd::BrowseSelectNextWord
            | CoreCmd::BrowseSelectPrevWord
            | CoreCmd::BrowseSelectNextLine
            | CoreCmd::BrowseSelectPrevLine
            | CoreCmd::BrowseSelectLineStart
            | CoreCmd::BrowseSelectLineEnd
            | CoreCmd::BrowseSelectTop
            | CoreCmd::BrowseSelectBottom
            | CoreCmd::BrowseSelectPageUp
            | CoreCmd::BrowseSelectPageDown
            | CoreCmd::BrowseSelectAll
            | CoreCmd::BrowseCursorNextParagraph
            | CoreCmd::BrowseCursorPrevParagraph
            | CoreCmd::BrowseCursorNextSentence
            | CoreCmd::BrowseCursorPrevSentence
            | CoreCmd::BrowseTabNext
            | CoreCmd::BrowseTabPrev
            | CoreCmd::BrowseNativeSelectionToggle
            | CoreCmd::BrowseCopy
            | CoreCmd::BrowseCopyAsText
            | CoreCmd::BrowseElementsList
            | CoreCmd::BrowseRefresh
            | CoreCmd::BrowseLiveRegionsToggle
            | CoreCmd::QuicknavNextHeading7
            | CoreCmd::QuicknavPrevHeading7
            | CoreCmd::QuicknavNextHeading8
            | CoreCmd::QuicknavPrevHeading8
            | CoreCmd::QuicknavNextHeading9
            | CoreCmd::QuicknavPrevHeading9
            | CoreCmd::QuicknavNextSlider
            | CoreCmd::QuicknavPrevSlider
            | CoreCmd::QuicknavNextGrouping
            | CoreCmd::QuicknavPrevGrouping
            | CoreCmd::QuicknavNextTab
            | CoreCmd::QuicknavPrevTab
            | CoreCmd::QuicknavNextFigure
            | CoreCmd::QuicknavPrevFigure
            | CoreCmd::QuicknavNextMenuItem
            | CoreCmd::QuicknavPrevMenuItem
            | CoreCmd::QuicknavNextToggleButton
            | CoreCmd::QuicknavPrevToggleButton
            | CoreCmd::QuicknavNextProgressBar
            | CoreCmd::QuicknavPrevProgressBar
            | CoreCmd::QuicknavNextMath
            | CoreCmd::QuicknavPrevMath
            | CoreCmd::QuicknavNextLiveRegion
            | CoreCmd::QuicknavPrevLiveRegion
            | CoreCmd::QuicknavNextLastLiveRegion
            | CoreCmd::QuicknavPrevLastLiveRegion
            | CoreCmd::QuicknavNextSameStyle
            | CoreCmd::QuicknavPrevSameStyle
            | CoreCmd::QuicknavNextDifferentStyle
            | CoreCmd::QuicknavPrevDifferentStyle
            | CoreCmd::QuicknavNextReference
            | CoreCmd::QuicknavPrevReference
            | CoreCmd::QuicknavPrevArticle => self.browse_command(c, rep, now, fx),
            CoreCmd::MouseLeftClick => {
                self.mouse_command(super::mouse::MouseCmd::LeftClick, rep, fx);
            }
            CoreCmd::MouseRightClick => {
                self.mouse_command(super::mouse::MouseCmd::RightClick, rep, fx);
            }
            CoreCmd::MouseMiddleClick => {
                self.mouse_command(super::mouse::MouseCmd::MiddleClick, rep, fx);
            }
            CoreCmd::MouseLeftClickItem => {
                self.mouse_command(super::mouse::MouseCmd::LeftClickItem, rep, fx);
            }
            CoreCmd::MouseRightClickItem => {
                self.mouse_command(super::mouse::MouseCmd::RightClickItem, rep, fx);
            }
            CoreCmd::MouseLeftLockToggle => {
                self.mouse_command(super::mouse::MouseCmd::LeftLockToggle, rep, fx);
            }
            CoreCmd::MouseRightLockToggle => {
                self.mouse_command(super::mouse::MouseCmd::RightLockToggle, rep, fx);
            }
            CoreCmd::MouseRouteToReview => {
                self.mouse_command(super::mouse::MouseCmd::RouteToReview, rep, fx);
            }
            CoreCmd::MouseReviewToPointer => {
                self.mouse_command(super::mouse::MouseCmd::ReviewToPointer, rep, fx);
            }
            CoreCmd::MouseSayPosition => {
                self.mouse_command(super::mouse::MouseCmd::SayPosition, rep, fx);
            }
            CoreCmd::ChooserActivate => self.chooser_activate(false, fx),
            CoreCmd::ChooserActivateSecondary => self.chooser_activate(true, fx),
            CoreCmd::ChooserNext => self.chooser_nav(crate::chooser::ChooserNav::Next, fx),
            CoreCmd::ChooserPrev => self.chooser_nav(crate::chooser::ChooserNav::Prev, fx),
            CoreCmd::ChooserPageDown => self.chooser_nav(crate::chooser::ChooserNav::PageDown, fx),
            CoreCmd::ChooserPageUp => self.chooser_nav(crate::chooser::ChooserNav::PageUp, fx),
            CoreCmd::ChooserFirst => self.chooser_nav(crate::chooser::ChooserNav::First, fx),
            CoreCmd::ChooserLast => self.chooser_nav(crate::chooser::ChooserNav::Last, fx),
            CoreCmd::ChooserCategoryNext => {
                self.chooser_nav(crate::chooser::ChooserNav::CategoryNext, fx);
            }
            CoreCmd::ChooserCategoryPrev => {
                self.chooser_nav(crate::chooser::ChooserNav::CategoryPrev, fx);
            }
            CoreCmd::ChooserBackspace => self.chooser_backspace(fx),
            CoreCmd::ChooserDeleteWord => self.chooser_delete_word(fx),
            CoreCmd::ChooserClearFilter => self.chooser_clear_filter(fx),
            CoreCmd::PromptHistoryPrev => self.prompt_history_prev(fx),
            CoreCmd::PromptHistoryNext => self.prompt_history_next(fx),
            CoreCmd::PromptCursorLeft => self.prompt_cursor_left(fx),
            CoreCmd::PromptCursorRight => self.prompt_cursor_right(fx),
            CoreCmd::PromptCursorHome => self.prompt_cursor_home(fx),
            CoreCmd::PromptCursorEnd => self.prompt_cursor_end(fx),
            CoreCmd::PromptBackspace => self.prompt_backspace(fx),
            CoreCmd::PromptDeleteChar => self.prompt_delete_char(fx),
            CoreCmd::PromptDeleteWord => self.prompt_delete_word(fx),
            CoreCmd::PromptClearLine => self.prompt_clear_line(fx),
            CoreCmd::InputCommandList => self.open_command_list(fx),
            CoreCmd::SpeechHistoryList => self.open_speech_history(fx),
            CoreCmd::NotificationsList => self.open_notifications_list(fx),
            CoreCmd::FindHistoryList => self.open_find_history(fx),
            CoreCmd::BrowseFind => self.open_find_prompt(fx),
            CoreCmd::BrowseFindNext => self.find_repeat(crate::find::FindDir::Forward, fx),
            CoreCmd::BrowseFindPrev => self.find_repeat(crate::find::FindDir::Backward, fx),
            CoreCmd::ReportChooserStatusToggle => {
                let v = !self.cmd.effective.report.chooser_status;
                if let Some(note) = self.apply_change(&Change::ReportChooserStatus(v), fx) {
                    self.toggled(
                        M::ReportChooserStatusOn,
                        M::ReportChooserStatusOff,
                        v,
                        &note,
                        fx,
                    );
                }
            }
            CoreCmd::ReportChooserTimeoutToggle => {
                let v = !self.cmd.effective.report.chooser_timeout;
                if let Some(note) = self.apply_change(&Change::ReportChooserTimeout(v), fx) {
                    self.toggled(
                        M::ReportChooserTimeoutOn,
                        M::ReportChooserTimeoutOff,
                        v,
                        &note,
                        fx,
                    );
                }
            }
            CoreCmd::ReportFindWrapToggle => {
                let v = !self.cmd.effective.report.find_wrap;
                if let Some(note) = self.apply_change(&Change::FindWrap(v), fx) {
                    self.toggled(M::ReportFindWrapOn, M::ReportFindWrapOff, v, &note, fx);
                }
            }
            CoreCmd::ReportFindCountToggle => {
                let v = !self.cmd.effective.report.find_count;
                if let Some(note) = self.apply_change(&Change::FindCount(v), fx) {
                    self.toggled(M::ReportFindCountOn, M::ReportFindCountOff, v, &note, fx);
                }
            }
            CoreCmd::ReportReviewFollowsToggle => {
                let v = !self.cmd.effective.report.review_follows;
                if let Some(note) = self.apply_change(&Change::ReviewFollows(v), fx) {
                    self.toggled(
                        M::ReportReviewFollowsOn,
                        M::ReportReviewFollowsOff,
                        v,
                        &note,
                        fx,
                    );
                }
            }
            CoreCmd::ReportReviewMarksToggle => {
                let v = !self.cmd.effective.report.review_marks;
                if let Some(note) = self.apply_change(&Change::ReviewMarks(v), fx) {
                    self.toggled(
                        M::ReportReviewMarksOn,
                        M::ReportReviewMarksOff,
                        v,
                        &note,
                        fx,
                    );
                }
            }
            CoreCmd::ReportSuggestionsAdaptiveToggle => {
                let v = !self.cmd.effective.report.suggestions_adaptive;
                if let Some(note) = self.apply_change(&Change::ReportSuggestionsAdaptive(v), fx) {
                    self.toggled(
                        M::ReportSuggestionsAdaptiveOn,
                        M::ReportSuggestionsAdaptiveOff,
                        v,
                        &note,
                        fx,
                    );
                }
            }
            CoreCmd::ReportMapFallbackToggle => {
                let v = !self.cmd.effective.report.map_fallback;
                if let Some(note) = self.apply_change(&Change::ReportMapFallback(v), fx) {
                    self.toggled(
                        M::ReportMapFallbackOn,
                        M::ReportMapFallbackOff,
                        v,
                        &note,
                        fx,
                    );
                }
            }
            CoreCmd::ReportMapPartialToggle => {
                let v = !self.cmd.effective.report.map_partial;
                if let Some(note) = self.apply_change(&Change::ReportMapPartial(v), fx) {
                    self.toggled(M::ReportMapPartialOn, M::ReportMapPartialOff, v, &note, fx);
                }
            }
            CoreCmd::ReportExperienceResetToggle => {
                let v = !self.cmd.effective.report.experience_reset;
                if let Some(note) = self.apply_change(&Change::ReportExperienceReset(v), fx) {
                    self.toggled(
                        M::ReportExperienceResetOn,
                        M::ReportExperienceResetOff,
                        v,
                        &note,
                        fx,
                    );
                }
            }
            CoreCmd::ReportExperienceUnavailableToggle => {
                let v = !self.cmd.effective.report.experience_unavailable;
                if let Some(note) = self.apply_change(&Change::ReportExperienceUnavailable(v), fx) {
                    self.toggled(
                        M::ReportExperienceUnavailableOn,
                        M::ReportExperienceUnavailableOff,
                        v,
                        &note,
                        fx,
                    );
                }
            }
            CoreCmd::ReportMapCellToggle => {
                let v = !self.cmd.effective.report.map_cell;
                if let Some(note) = self.apply_change(&Change::ReportMapCell(v), fx) {
                    self.toggled(M::ReportMapCellOn, M::ReportMapCellOff, v, &note, fx);
                }
            }
            CoreCmd::BraillePanLeft => self.braille_ctl(
                gorca_braille::BrailleControl::Pan {
                    dir: gorca_braille::PanDir::Left,
                    step: gorca_braille::PanStep::Page,
                },
                fx,
            ),
            CoreCmd::BraillePanRight => self.braille_ctl(
                gorca_braille::BrailleControl::Pan {
                    dir: gorca_braille::PanDir::Right,
                    step: gorca_braille::PanStep::Page,
                },
                fx,
            ),
            CoreCmd::BraillePanLeftHalf => self.braille_ctl(
                gorca_braille::BrailleControl::Pan {
                    dir: gorca_braille::PanDir::Left,
                    step: gorca_braille::PanStep::Half,
                },
                fx,
            ),
            CoreCmd::BraillePanRightHalf => self.braille_ctl(
                gorca_braille::BrailleControl::Pan {
                    dir: gorca_braille::PanDir::Right,
                    step: gorca_braille::PanStep::Half,
                },
                fx,
            ),
            CoreCmd::BraillePanLeftCell => self.braille_ctl(
                gorca_braille::BrailleControl::Pan {
                    dir: gorca_braille::PanDir::Left,
                    step: gorca_braille::PanStep::Cell,
                },
                fx,
            ),
            CoreCmd::BraillePanRightCell => self.braille_ctl(
                gorca_braille::BrailleControl::Pan {
                    dir: gorca_braille::PanDir::Right,
                    step: gorca_braille::PanStep::Cell,
                },
                fx,
            ),
            CoreCmd::BrailleRefresh => self.braille_ctl(gorca_braille::BrailleControl::Refresh, fx),
            CoreCmd::InfoCoverage => self.cmd_info_coverage(rep, fx),
            CoreCmd::BrowseCoverageList => self.cmd_browse_coverage_list(fx),
            CoreCmd::BrowseCoverageAlternative => self.cmd_browse_coverage_alternative(fx),
            CoreCmd::BrowseRelated => self.cmd_browse_related(fx),
            CoreCmd::BrowseGist => self.cmd_browse_gist(rep, fx),
            CoreCmd::InfoSuggestions => self.cmd_info_suggestions(rep, fx),
            CoreCmd::BrowseMap => self.cmd_browse_map(fx),
            CoreCmd::BrowseExperienceMap => self.cmd_browse_experience_map(fx),
            CoreCmd::ExperienceReset => self.cmd_experience_reset(fx),
            CoreCmd::MapOpen => self.cmd_map_open(fx),
            CoreCmd::MapMoveUp => self.cmd_map_move(gorca_map::MapDir::Up, fx),
            CoreCmd::MapMoveDown => self.cmd_map_move(gorca_map::MapDir::Down, fx),
            CoreCmd::MapMoveLeft => self.cmd_map_move(gorca_map::MapDir::Left, fx),
            CoreCmd::MapMoveRight => self.cmd_map_move(gorca_map::MapDir::Right, fx),
            CoreCmd::MapZoomIn => self.cmd_map_zoom_in(fx),
            CoreCmd::MapZoomOut => self.cmd_map_zoom_out(fx),
            CoreCmd::MapMembersNext => self.cmd_map_members(true, fx),
            CoreCmd::MapMembersPrev => self.cmd_map_members(false, fx),
            CoreCmd::MapActivate => self.cmd_map_activate(fx),
            CoreCmd::MapWhere => self.cmd_map_where(fx),
            CoreCmd::MapLens => self.cmd_map_lens(fx),
            CoreCmd::MapFocus => self.cmd_map_focus(fx),
            CoreCmd::MapExit => self.cmd_map_exit(fx),
            CoreCmd::MapSource => self.cmd_map_source(fx),
            CoreCmd::OnboardingStart => self.cmd_onboarding_start(fx),
            CoreCmd::OnboardingReset => self.cmd_onboarding_reset(fx),
            CoreCmd::OnboardingStatus => self.cmd_onboarding_status(fx),
        }
        self.onboarding_on_command(c, fx);
        self.experience_commit(experience_event, now);
    }

    /// Emit a braille control effect (ADR-0009 §10.1). Never stops speech and never advances the
    /// epoch; silent (no-op) when no display is Ready.
    fn braille_ctl(&mut self, ctl: gorca_braille::BrailleControl, fx: &mut ReaderEffects) {
        self.braille_control(ctl, fx);
    }

    fn toggled(&mut self, on_msg: M, off_msg: M, on: bool, note: &str, fx: &mut ReaderEffects) {
        self.cmd.republish();
        let (full, word) = if on {
            (on_msg, M::StateOn)
        } else {
            (off_msg, M::StateOff)
        };
        self.confirm_noted(t(full), t(word), note, fx);
    }

    fn say_ring(&mut self, fx: &mut ReaderEffects) {
        let ring = self.cmd.ring;
        let v = self.level(ring);
        self.say(&msg!(RingSay, name = ring.name(), v = v), fx);
    }

    fn level(&self, ring: Ring) -> u8 {
        let s = &self.cmd.effective.speech;
        match ring {
            Ring::Rate => s.rate,
            Ring::Pitch => s.pitch,
            Ring::Volume => s.volume,
        }
    }

    /// Change a voice parameter. The new levels go to the speech lane **before** the
    /// confirmation, so "rate 55" is spoken at rate 55 (ADR-0005 6.2).
    fn step_ring(&mut self, ring: Ring, steps: i16, fx: &mut ReaderEffects) {
        let step = i16::from(self.cmd.effective.speech.rate_step);
        let cur = i16::from(self.level(ring));
        let v = u8::try_from((cur + steps * step).clamp(0, 100)).unwrap_or(50);
        let change = match ring {
            Ring::Rate => Change::Rate(v),
            Ring::Pitch => Change::Pitch(v),
            Ring::Volume => Change::Volume(v),
        };
        let Some(note) = self.apply_change(&change, fx) else {
            return;
        };
        self.cmd.ring = ring;
        self.cmd.republish();
        self.send_levels(fx);
        self.confirm_noted(&format!("{} {v}", ring.name()), &v.to_string(), &note, fx);
    }

    /// Send the effective voice levels if they differ from what the speech lane has.
    pub(crate) fn send_levels(&mut self, fx: &mut ReaderEffects) {
        let l = self.cmd.levels();
        if self.cmd.sent_levels != Some(l) {
            self.cmd.sent_levels = Some(l);
            fx.push(ReaderEffect::SpeechCtl(SpeechCtl::SetParams(l)));
        }
        let c = self.cmd.capital_levels();
        if self.cmd.sent_capitals != Some(c) {
            self.cmd.sent_capitals = Some(c);
            fx.push(ReaderEffect::SpeechCtl(SpeechCtl::SetCapitals(c)));
        }
    }

    /// `gorca.quit`: the first press asks for confirmation and arms [`QUIT_CONFIRM_TIMEOUT`];
    /// a second press inside that deadline (or an explicit double-tap) quits cleanly through the
    /// daemon. The deadline is the Reader's own, independent of the input lane's multi-press
    /// window, so the user can hear the prompt before answering; any other command disarms it.
    fn quit_cmd(&mut self, rep: u8, now: Instant, fx: &mut ReaderEffects) {
        let armed = self.cmd.quit_deadline.is_some_and(|d| now <= d);
        if rep >= 2 || armed {
            self.cmd.quit_deadline = None;
            let text = t(M::GorcaQuitting);
            self.say(text, fx);
            self.braille_notice_text(text, fx);
            fx.push(ReaderEffect::Daemon(DaemonRequest::Quit));
        } else {
            let deadline = now + QUIT_CONFIRM_TIMEOUT;
            self.cmd.quit_deadline = Some(deadline);
            fx.push(ReaderEffect::ArmTimer(deadline));
            let text = t(M::GorcaQuitConfirm);
            self.say(text, fx);
            self.braille_notice_text(text, fx);
        }
    }

    /// Drop an expired quit confirmation when its timer fires; a later deadline is re-armed.
    pub(crate) fn quit_timer(&mut self, now: Instant, fx: &mut ReaderEffects) {
        match self.cmd.quit_deadline {
            Some(d) if now >= d => self.cmd.quit_deadline = None,
            Some(d) => fx.push(ReaderEffect::ArmTimer(d)),
            None => {}
        }
    }

    /// The node the user is on: the focused one, or the one about to be.
    pub(crate) fn current_node(&self) -> Option<NodeKey> {
        match self.focus {
            FocusState::Focused { node, .. } => Some(node),
            FocusState::Settling { candidate, .. } => Some(candidate),
            FocusState::Orphaned { last, .. } => Some(last),
            FocusState::NoFocus => None,
        }
    }

    /// Must the explain log withhold the text of what was said about `node`? A password field's
    /// words are never logged, whatever the opt-in. Fail closed: when the node has left the mirror
    /// (a dialog that closed) or the utterance was not about a node, secrecy cannot be determined
    /// and the text is withheld.
    pub(crate) fn explain_withholds_text(&self, node: Option<&Arc<NodeSnapshot>>) -> bool {
        match node {
            Some(n) => {
                crate::present::node::is_secret(&self.fused_entry(n), n)
                    || self.last_spoken_is_sensitive()
            }
            None => true,
        }
    }

    /// `debug.explain_last` (dev builds): log where the words of the last utterance came from and
    /// say a short summary. Reads the mirror only; the fused entry of the node the utterance was
    /// about is read as it is now. Never touches the key path.
    fn explain_last(&mut self, fx: &mut ReaderEffects) {
        let Some(u) = self.cmd.last_spoken.clone() else {
            self.say(t(M::ExplainNone), fx);
            return;
        };
        let node = self
            .cmd
            .last_spoken_node
            .and_then(|k| self.dir.lookup(k).hit());
        let entry = node.as_ref().and_then(|n| n.sem().entry.clone());
        let secret = self.explain_withholds_text(node.as_ref());
        // The IR the words actually spoken were made from, kept when they were built (rows,
        // groups, the extension's and the policy's edits). Only a focus presentation keeps one;
        // for any other utterance the report says so. Redacted, so a secret's content cannot be
        // listed.
        let ir = self
            .last_ir
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .filter(|(id, _)| *id == u.id)
            .map(|(_, ir)| ir);
        let connector = self
            .cmd
            .last_spoken_node
            .and_then(|k| self.dir.connector_kind(k.app));
        let r = super::diag::log_report_for(
            &self.sources,
            &u,
            entry.as_deref(),
            ir.as_ref(),
            secret,
            connector,
        );
        let text = msg!(
            ExplainSummary,
            segments = r.segments.len(),
            catalogue = r.catalogue(),
            literal = r.literal(),
            groups = r.group_count(),
            hedged = r.hedged(),
            tainted = r.tainted(),
        );
        self.say(&text, fx);
    }

    /// `info.caret_where` on a focused node whose extents the mirror never fetched: one
    /// Interactive bounds read, answered through the pending-info path (like `info.where_am_i`).
    pub(crate) fn ask_caret_where_bounds(
        &mut self,
        node: NodeKey,
        repeat: u8,
        fx: &mut ReaderEffects,
    ) {
        let epoch = self.epoch.current();
        self.cmd.pending = Some(PendingInfo {
            kind: PendingKind::CaretWhere,
            node,
            repeat,
            epoch,
            window: false,
            hops: 0,
        });
        fx.push(ReaderEffect::Fetch {
            node,
            mask: PropMask::BOUNDS,
            class: BudgetClass::Interactive,
            epoch,
            kind: crate::reader::FetchKind::Info,
        });
    }

    fn ask_node(&mut self, kind: PendingKind, repeat: u8, fx: &mut ReaderEffects) {
        let Some(node) = self.current_node() else {
            self.say_error(t(M::NoFocus), fx);
            return;
        };
        if kind == PendingKind::WhereAmI {
            // Policies see the ancestry demand, with what the mirror could serve for it.
            let outcome = match self.dir.view(node) {
                Lookup::Hit(v) if v.stale.is_empty() => DemandOutcome::Hit,
                Lookup::Hit(v) => DemandOutcome::Stale { mask: v.stale },
                Lookup::Miss => DemandOutcome::Miss,
                Lookup::Gone => DemandOutcome::Gone,
            };
            fx.push(ReaderEffect::Demand {
                node,
                why: DemandWhy::WhereAmI,
                outcome,
            });
        }
        match self.dir.lookup(node) {
            Lookup::Hit(snap) => self.answer_or_refetch(kind, repeat, 0, &snap, fx),
            Lookup::Miss => {
                let epoch = self.epoch.current();
                self.cmd.pending = Some(PendingInfo {
                    kind,
                    node,
                    repeat,
                    epoch,
                    window: false,
                    hops: 0,
                });
                fx.push(ReaderEffect::Fetch {
                    node,
                    mask: PropMask::PRESENT | PropMask::PARENT,
                    class: BudgetClass::Interactive,
                    epoch,
                    kind: crate::reader::FetchKind::Info,
                });
            }
            Lookup::Gone => self.say_error(t(M::FocusGone), fx),
        }
    }

    /// `info.window_title` re-reads the window itself (one Interactive fetch, bounded by the
    /// connector's deadline; the cached name answers when it times out). The title of a page
    /// changes without the frame's name being re-read, so the mirror copy may be arbitrarily
    /// old. Every other command answers from the snapshot at hand.
    fn answer_or_refetch(
        &mut self,
        kind: PendingKind,
        repeat: u8,
        hops: u8,
        snap: &Arc<NodeSnapshot>,
        fx: &mut ReaderEffects,
    ) {
        if kind == PendingKind::WindowTitle {
            let chain = info::ancestry(&self.dir, snap);
            if let Some(w) = chain
                .iter()
                .find(|n| crate::nodekind::is_window_role(crate::nodekind::role_of(n)))
            {
                let epoch = self.epoch.current();
                let node = w.key();
                self.cmd.pending = Some(PendingInfo {
                    kind,
                    node,
                    repeat,
                    epoch,
                    window: true,
                    hops: 0,
                });
                fx.push(ReaderEffect::Fetch {
                    node,
                    mask: PropMask::PRESENT | PropMask::PARENT,
                    class: BudgetClass::Interactive,
                    epoch,
                    kind: crate::reader::FetchKind::Info,
                });
                return;
            }
            // The mirror's ancestry stops short of the window (a deep page whose upper levels
            // were not fetched yet, or evicted): follow the first missing parent by fetch, one
            // hop per reply, instead of answering "unavailable".
            if let Some(up) = chain.last().and_then(|top| top.parent())
                && hops < MAX_TITLE_HOPS
            {
                let epoch = self.epoch.current();
                self.cmd.pending = Some(PendingInfo {
                    kind,
                    node: up,
                    repeat,
                    epoch,
                    window: false,
                    hops: hops + 1,
                });
                fx.push(ReaderEffect::Fetch {
                    node: up,
                    mask: PropMask::PRESENT | PropMask::PARENT,
                    class: BudgetClass::Interactive,
                    epoch,
                    kind: crate::reader::FetchKind::Info,
                });
                return;
            }
        }
        self.answer_node(kind, repeat, snap, fx);
    }

    /// Finish a node-based command from a snapshot (mirror hit, or the fetch reply).
    pub(crate) fn answer_node(
        &mut self,
        kind: PendingKind,
        repeat: u8,
        snap: &Arc<NodeSnapshot>,
        fx: &mut ReaderEffects,
    ) {
        if kind == PendingKind::CaretWhere {
            self.answer_caret_where(repeat, Some(snap), fx);
            return;
        }
        let chain = info::ancestry(&self.dir, snap);
        let words = self.chain_words(&chain);
        let secret = chain.first().is_some_and(|n| self.info_is_secret(n));
        let level = self.cmd.effective.verbosity.level;
        let mut error = false;
        let text = match kind {
            PendingKind::WhereAmI => info::where_am_i(&chain, &words, repeat, level),
            PendingKind::WindowTitle => {
                let app = snap.key().app;
                let title = info::window_title(&chain, &words).inspect(|t| {
                    self.cmd.last_title = Some((app, t.clone()));
                });
                let title = title.or_else(|| {
                    self.cmd
                        .last_title
                        .as_ref()
                        .filter(|(a, _)| *a == app)
                        .map(|(_, t)| t.clone())
                });
                match title {
                    Some(t) if repeat >= 2 => info::spell(&t),
                    Some(t) => t,
                    None => {
                        error = true;
                        t(M::WindowTitleUnavailable).to_owned()
                    }
                }
            }
            PendingKind::NodeInfo => info::node_info(&chain, &words),
            PendingKind::FocusShortcut => {
                if !secret && let Some(keys) = words.first().and_then(|w| w.focus_shortcut.clone())
                {
                    keys
                } else {
                    error = true;
                    t(M::InfoNoFocusShortcut).to_owned()
                }
            }
            PendingKind::LinkDestination => {
                if !secret && let Some(url) = words.first().and_then(|w| w.link_destination.clone())
                {
                    url
                } else {
                    error = true;
                    t(M::InfoNoLinkDestination).to_owned()
                }
            }
            PendingKind::Details => {
                let has_details = words.first().is_some_and(|w| w.has_details);
                let mut detail = None;
                if !secret
                    && let Some(k) = words.first().and_then(|w| w.details_target)
                    && let Lookup::Hit(t) = self.dir.lookup(k)
                    && !self.info_is_secret(&t)
                {
                    let tw = self.info_words(&t);
                    detail = tw
                        .description
                        .clone()
                        .or_else(|| tw.name.clone())
                        .or_else(|| tw.values.first().cloned());
                }
                // A node that declares `aria-details` has a relation target, not its own
                // description: an unrelated tooltip/description is never spoken as its details.
                if detail.is_none() && !secret && !has_details {
                    detail = words.first().and_then(|w| w.description.clone());
                }
                if let Some(text) = detail {
                    text
                } else {
                    error = true;
                    if has_details && !secret {
                        t(M::InfoDetailsUnavailable).to_owned()
                    } else {
                        t(M::InfoNoDetails).to_owned()
                    }
                }
            }
            PendingKind::CaretWhere => {
                self.answer_caret_where(repeat, Some(snap), fx);
                return;
            }
        };
        if error {
            self.say_error(&text, fx);
        } else {
            self.say_app(&text, fx);
            self.braille_info_text(&text, fx);
        }
    }

    /// A reply for a pending command. `true` when it was consumed by one.
    pub(crate) fn take_pending_reply(
        &mut self,
        node: NodeKey,
        epoch: Epoch,
        result: Option<Arc<NodeSnapshot>>,
        fx: &mut ReaderEffects,
    ) -> bool {
        let Some(p) = self.cmd.pending else {
            return false;
        };
        if p.node != node || p.epoch != epoch {
            return false;
        }
        self.cmd.pending = None;
        // A fetch that failed answers from the cache: a possibly old title beats silence.
        match result.or_else(|| self.dir.lookup(node).hit()) {
            // A hop of the climb that reached the window itself, fresh: it is the answer.
            Some(snap)
                if p.kind == PendingKind::WindowTitle
                    && p.hops > 0
                    && !p.window
                    && crate::nodekind::is_window_role(crate::nodekind::role_of(&snap)) =>
            {
                self.answer_node(p.kind, p.repeat, &snap, fx);
            }
            Some(snap) if p.kind == PendingKind::WindowTitle && !p.window => {
                self.answer_or_refetch(p.kind, p.repeat, p.hops, &snap, fx);
            }
            Some(snap) => self.answer_node(p.kind, p.repeat, &snap, fx),
            None if p.kind == PendingKind::CaretWhere => {
                self.answer_caret_where(p.repeat, None, fx);
            }
            None => {
                // No snapshot at all: the last title read for this application still beats
                // "not responding" for a window title.
                let last = self
                    .cmd
                    .last_title
                    .as_ref()
                    .filter(|(a, _)| *a == p.node.app && p.kind == PendingKind::WindowTitle)
                    .map(|(_, t)| t.clone());
                match last {
                    Some(t) => self.say_app(&t, fx),
                    None => self.say_error(t(M::AppNotResponding), fx),
                }
            }
        }
        true
    }

    /// Learn mode: describe the key, do not run it (LM-2).
    pub(crate) fn describe(
        &mut self,
        intent: &KeyIntent,
        cmd: Option<CmdId>,
        fx: &mut ReaderEffects,
    ) {
        let key = key_description(intent);
        let braille = intent.chord.is_some_and(|c| {
            c.mods.contains(gorca_input_api::Modifiers::BRAILLE)
                && matches!(c.key, gorca_input_api::KeyRef::Brl(_))
        });
        let ext_help = cmd
            .and_then(|c| crate::ExtCommands::installed().and_then(|e| e.get(c)))
            .map(|s| {
                gorca_i18n::ext::resolve_for(&s.help, gorca_i18n::language(), &s.ext).into_owned()
            });
        // ADR-0032 PK-9: a key an add-on has released to the page is described as that.
        let passed = self.pass_releases(&intent.event);
        let help = match cmd.and_then(CoreCmd::from_id) {
            _ if passed => t(M::InputHelpPassed).to_owned(),
            None if ext_help.is_some() => ext_help.unwrap_or_default(),
            Some(c) => {
                let h = c.spec().help_text();
                if let super::spec::Availability::Planned(_) = c.spec().available {
                    msg!(InputHelpPlanned, help = h)
                } else {
                    match c.spec().gate {
                        // RG-7: a gated command is described normally, with a note while its
                        // gate is closed. The virtual-copy gate is the ordinary state of Ctrl+C
                        // (the browser owns it), so no note is needed there.
                        Some(super::spec::RuntimeGate::Pointer) if !self.cmd.pointer.is_open() => {
                            format!("{h}, {}", t(M::MouseNotAvailableNow))
                        }
                        Some(
                            gate @ (super::spec::RuntimeGate::Preview
                            | super::spec::RuntimeGate::Related
                            | super::spec::RuntimeGate::Summaries
                            | super::spec::RuntimeGate::ExperienceMap
                            | super::spec::RuntimeGate::Map),
                        ) if !self.preview_gate_note(gate) => {
                            msg!(InputHelpPreviewDisabled, help = h)
                        }
                        Some(
                            super::spec::RuntimeGate::VirtualCopy
                            | super::spec::RuntimeGate::Pointer
                            | super::spec::RuntimeGate::Preview
                            | super::spec::RuntimeGate::Related
                            | super::spec::RuntimeGate::Summaries
                            | super::spec::RuntimeGate::ExperienceMap
                            | super::spec::RuntimeGate::Map,
                        )
                        | None => h.to_owned(),
                    }
                }
            }
            None if braille => t(M::BrailleKeyUnbound).to_owned(),
            None => t(M::InputHelpUnbound).to_owned(),
        };
        self.say(
            &msg!(InputHelpLine, key = key.as_str(), help = help.as_str()),
            fx,
        );
    }

    pub(crate) fn on_control(&mut self, m: ControlMsg, now: Instant, fx: &mut ReaderEffects) {
        match m {
            ControlMsg::Mode(m) => self.on_mode(m, fx),
            ControlMsg::Settings(SettingsMsg::Loaded(l)) => self.on_loaded(&l, fx),
            ControlMsg::Settings(SettingsMsg::ProfilesSaved(r)) => self.profiles_saved(&r, fx),
            ControlMsg::Settings(SettingsMsg::Prewarm(p)) => self.profiles_prewarmed(&p),
            ControlMsg::Settings(SettingsMsg::InputProfileSaved(r)) => {
                self.input_profile_saved(&r, fx);
            }
            ControlMsg::Settings(SettingsMsg::SaveResult(r)) => {
                let (text, error) = match r {
                    SaveResult::Saved => (t(M::SettingsSaved), false),
                    SaveResult::FileChanged => (t(M::SettingsNotSavedChanged), false),
                    SaveResult::NewerSchema => (t(M::SettingsNotSavedNewer), false),
                    SaveResult::Failed => (t(M::SettingsSaveFailed), true),
                    SaveResult::OutcomeUnknown => (t(M::SettingsSaveUnknown), true),
                };
                if error {
                    self.say_error(text, fx);
                } else {
                    self.say(text, fx);
                }
            }
            ControlMsg::Settings(SettingsMsg::Text(snapshot)) => {
                self.set_text_snapshot(snapshot);
            }
            ControlMsg::Input(n) => self.on_input_notice(n, fx),
            ControlMsg::Pointer(m) => self.on_pointer(m, now, fx),
            ControlMsg::PointerReply(r) => self.on_pointer_reply(r, now, fx),
            ControlMsg::PointerHint(h) => self.cmd.pointer_hint = Some(h),
            ControlMsg::Diagnostics(n) => match n {
                DiagNotice::Saved(path) => {
                    if self.cmd.effective.report.diagnostics {
                        self.announce(&msg!(DiagnosticsSaved, path = path.as_ref()), fx);
                    }
                }
                DiagNotice::Failed => self.announce_error(t(M::DiagnosticsFailed), fx),
            },
            ControlMsg::ReaderRestart => self.announce(t(M::Restart), fx),
            ControlMsg::Plugin(n) => self.on_plugin_notice(n, fx),
            ControlMsg::Onboarding(n) => self.on_onboarding_notice(n, fx),
            ControlMsg::Control(req) => self.on_control_request(*req, now, fx),
        }
    }

    /// Add-on notices (ADR-0031 §2.3.2): each `report.addon_*` field silences its notice; the
    /// unusable trust file notice is security text and always speaks.
    fn on_plugin_notice(&mut self, n: PluginNotice, fx: &mut ReaderEffects) {
        if !self.startup_notices_done {
            self.startup_plugin_notices.push(n);
            return;
        }
        self.speak_plugin_notice(n, fx);
    }

    fn speak_plugin_notice(&mut self, n: PluginNotice, fx: &mut ReaderEffects) {
        match n {
            PluginNotice::TrustFileUnusable => {
                self.announce(t(M::AddonTrustUnusable), fx);
            }
            PluginNotice::AddonFound { name } => {
                if self.cmd.effective.report.addon_found {
                    self.announce(&msg!(AddonFound, name = name.as_ref()), fx);
                }
            }
            PluginNotice::AddonChanged { name } => {
                if self.cmd.effective.report.addon_changed {
                    self.announce(&msg!(AddonChanged, name = name.as_ref()), fx);
                }
            }
            PluginNotice::AddonIncompatible { name } => {
                if self.cmd.effective.report.addon_incompatible {
                    self.announce(&msg!(AddonIncompatible, name = name.as_ref()), fx);
                }
            }
        }
    }

    fn on_input_notice(&mut self, n: InputNotice, fx: &mut ReaderEffects) {
        match n {
            InputNotice::HeldByOtherScreenReader => {
                if !self.cmd.told_held {
                    self.cmd.told_held = true;
                    self.announce(t(M::InputHeldByOther), fx);
                }
            }
            InputNotice::Unavailable => {
                if !self.cmd.told_unavailable {
                    self.cmd.told_unavailable = true;
                    self.announce(t(M::InputUnavailable), fx);
                }
            }
            InputNotice::Lost => {
                if !self.cmd.told_lost {
                    self.cmd.told_lost = true;
                    self.announce(t(M::InputUnavailable), fx);
                }
            }
            InputNotice::ModifierStuck(keysym) => {
                let name = match keysym {
                    0xff63 => t(M::InputKeyInsert),
                    0xff9e => t(M::InputKeyKpInsert),
                    0xffe5 => t(M::InputKeyCapsLock),
                    _ => t(M::InputKeyGorca),
                };
                self.announce(&msg!(InputStuck, name = name), fx);
            }
            InputNotice::Restored => {
                self.cmd.told_unavailable = false;
                if self.cmd.told_lost {
                    self.cmd.told_lost = false;
                    self.announce(t(M::InputRestored), fx);
                }
            }
        }
    }

    /// Apply a live `report.synthetic_structure` change to the plugin service and every open
    /// document (SF-8): the bridge follows the service, and each document re-runs its structure
    /// pass (dissolving or rebuilding containers) on the next flush.
    fn sync_synthetic_structure(&self) {
        let on = self.cmd.effective.report.synthetic_structure;
        let Some(plugins) = &self.plugins else {
            return;
        };
        plugins.set_structure_enabled(on);
        if let Some(web) = &self.web {
            for h in web.docs.all() {
                let _ = h.ctl.try_send(crate::doc_actor::DocCtl::StructureChanged);
            }
        }
    }

    /// A new configuration (startup, file change, explicit reload, own save).
    fn on_loaded(&mut self, l: &Arc<LoadedSettings>, fx: &mut ReaderEffects) {
        // A Control1 `Reload`: its reply completes here and its load is silent (CTL-4).
        let control_reload = if l.cause == LoadCause::Explicit {
            self.cmd
                .profiles
                .as_mut()
                .and_then(super::profiles::ProfileRuntime::control_take_reload)
        } else {
            None
        };
        let old_synthetic = self.cmd.effective.report.synthetic_structure;
        let old = std::mem::replace(&mut self.cmd.file, l.settings.clone());
        self.cmd.input_profiles = l.input_profiles.clone();
        // A suspension is session state of a pin that still exists (ADR-0032 UP-4): a hand
        // edit that removed the entry or changed its mode ends it.
        self.cmd.input_suspended.retain(|k| {
            self.cmd.input_profiles.get(k) == Some(gorca_config::input_profile::InputMode::PinFocus)
        });
        if let Some(layers) = &l.profiles {
            self.profiles_loaded(layers, l.cause, fx);
        }
        match l.cause {
            LoadCause::Startup | LoadCause::Layouts | LoadCause::ContentEdit => {}
            LoadCause::FileChanged => self.cmd.overlay.drop_changed(&old, &l.settings),
            LoadCause::Explicit | LoadCause::Saved => {
                self.cmd.overlay = gorca_config::Overlay::default();
            }
        }
        self.cmd.file_hash = l.hash;
        self.cmd.newer_schema = l.newer_schema;
        self.cmd.clock_24h = l.clock_24h;
        let keys_changed = self.keys.modifiers != l.mode_keys.modifiers
            || self.keys.commands != l.mode_keys.commands
            || self.keys.exact != l.mode_keys.exact
            || self.keys.quick_nav != l.mode_keys.quick_nav
            || self.keys.map_commands != l.mode_keys.map_commands
            || self.keys.map_exact != l.mode_keys.map_exact
            || self.keys.web_escape != l.mode_keys.web_escape
            || self.keys.letters != l.mode_keys.letters
            || self.keys.gated != l.mode_keys.gated
            || self.keys.hatch != l.mode_keys.hatch;
        self.cmd.republish();
        if self.cmd.effective.report.synthetic_structure != old_synthetic {
            self.sync_synthetic_structure();
        }
        // X-5: a live configuration load may add or remove an application pattern; every open
        // document re-checks its owning application and marks itself secret at once on a match.
        if let Some(web) = &self.web {
            for h in web.docs.all() {
                let _ = h.ctl.try_send(crate::doc_actor::DocCtl::SensitiveChanged);
            }
        }
        self.cmd.text_runtime_dirty = true;
        // Messages and role words follow the speech language of the new settings.
        gorca_i18n::set_language(gorca_i18n::Lang::from_code(
            &self.cmd.effective.speech.language,
        ));
        self.braille_on_settings(fx);
        // `browse.selection_model` seeds each browse run until the user toggled the model in it
        // (ADR-0034 §2.6 QS-1/QS-2).
        let model_changed = self.sync_selection_model_from_settings(fx);
        // The grab set follows the keymap (HR-1): re-sent only when the keys changed, and
        // always once at startup, which is when the source learns what to grab.
        self.keys = l.mode_keys.clone();
        // A configuration load drops every derived preview field (ADR-0036 §5.3).
        self.clear_representation_cache();
        self.refresh_open_gates();
        // `mouse.enabled` (a Base key) drives the pointer gate; only a change moves it.
        if self.cmd.pointer.enabled() != l.settings.mouse.enabled {
            self.on_pointer(
                super::pointer_gate::PointerMsg::Enabled(l.settings.mouse.enabled),
                self.now,
                fx,
            );
        }
        if keys_changed
            || l.cause == LoadCause::Startup
            || (model_changed && matches!(self.mode, Mode::Browse { .. }))
        {
            fx.push(ReaderEffect::SetGrabSet(self.current_grabs()));
        }
        self.send_levels(fx);
        let new_problems = l.problems_hash != self.cmd.problems_hash;
        self.cmd.problems.clone_from(&l.problems);
        self.cmd.problems_hash = l.problems_hash;
        let n = l.problems.len();
        let reloaded = if n > 0 && new_problems {
            msg!(SettingsReloadedProblems, n = n)
        } else {
            t(M::SettingsReloaded).to_owned()
        };
        match l.cause {
            // Onboarding patches gorca.toml from the daemon; the watcher reports FileChanged and
            // that self-write must not talk over the next tutorial prompt (ADR-0012 §2.9).
            LoadCause::FileChanged if self.onboarding_active() => {}
            LoadCause::Explicit if control_reload.is_some() => {}
            LoadCause::FileChanged | LoadCause::Explicit => {
                self.announce(&reloaded, fx);
            }
            LoadCause::Startup => {
                if n > 0 {
                    self.announce(&msg!(SettingsStartupProblems, n = n), fx);
                }
            }
            LoadCause::Saved => self.announce(t(M::SettingsSaved), fx),
            LoadCause::Layouts | LoadCause::ContentEdit => {}
        }
        if l.caps_lock_dropped && !self.cmd.told_caps {
            self.cmd.told_caps = true;
            self.announce(t(M::InputCapsDropped), fx);
        }
        if l.cause == LoadCause::Startup && !self.startup_notices_done {
            self.flush_startup_notices(fx);
        }
        if l.cause == LoadCause::Startup && self.onboarding_boot_ready() {
            self.onboarding_start_boot(fx);
        }
        if let Some(reply) = control_reload {
            super::control::reply_reload(&reply, l);
        }
    }

    /// Swap in a new dictionary and symbol snapshot (ADR-0017 PI-3). The Reader does not
    /// compile or read anything: the config task owns the files and sends a ready snapshot.
    pub fn set_text_snapshot(&mut self, snapshot: Arc<TextSnapshot>) {
        self.cmd.text_snapshot = Some(snapshot);
        self.cmd.text_runtime_dirty = true;
    }

    /// The session's D1 temporary dictionary layer (engine and tests; the CLI rejects it).
    pub fn set_text_temp_layer(&mut self, layer: Option<Arc<CompiledLayer>>) {
        self.cmd.text_temp = layer;
        self.cmd.text_runtime_dirty = true;
    }

    /// The cached text runtime (tests and diagnostics).
    pub fn text_runtime(&self) -> Option<&Arc<TextRuntime>> {
        self.cmd.text_runtime.as_ref()
    }

    /// Rebuild the runtime from the current snapshot, speech settings, active profiles, matching
    /// extensions and the session layer (ADR-0017 PI-2). Safe mode bypasses every user/profile/
    /// extension/temp layer and both symbol overlays (shipped D6 and symbol tables only, DL-4);
    /// `speech.dictionaries = false` bypasses D1-D5 only, keeping D6 and all symbol tables.
    pub(crate) fn rebuild_text_runtime(&mut self) {
        self.cmd.text_runtime_dirty = false;
        let Some(snapshot) = self.cmd.text_snapshot.clone() else {
            self.cmd.text_runtime = None;
            return;
        };
        let speech = &self.cmd.effective.speech;
        let language = if speech.language.trim().is_empty() {
            "en".to_owned()
        } else {
            speech.language.trim().to_owned()
        };
        let setup = VoiceSetup {
            language: Arc::from(language),
            output_module: Arc::from(speech.output_module.trim()),
            voice: Arc::from(speech.voice.trim()),
            voices: speech
                .voices
                .iter()
                .map(|(lang, voice)| LangVoice {
                    language: Arc::from(lang.as_str()),
                    voice: Arc::from(voice.as_str()),
                })
                .collect(),
            auto_switch: speech.auto_switch,
        };
        let plan = LangPlan::from_setup(&setup);
        let safe = self.safe_mode_active()
            || self
                .cmd
                .profiles
                .as_ref()
                .is_some_and(|rt| rt.snapshot_mode() == ProfileMode::Disabled);
        let scope = if safe {
            DictScope::off()
        } else {
            let app = self.current_node().and_then(|n| self.dir.app_name(n.app));
            let (profiles, extensions) = match self.cmd.profiles.as_mut() {
                Some(rt) => (
                    if speech.dictionaries {
                        rt.active_user_profiles()
                    } else {
                        Vec::new()
                    },
                    rt.extensions_for_app(app.as_deref()),
                ),
                None => (Vec::new(), Vec::new()),
            };
            let mut scope = DictScope::new();
            scope.enabled = speech.dictionaries;
            scope.profiles = profiles.into_iter().map(Arc::from).collect();
            // Matching enabled extensions stay in scope for S2 symbol layers even when
            // `speech.dictionaries = false` (D5 itself is gated by `enabled`).
            scope.extensions = extensions.into_iter().map(Arc::from).collect();
            scope.temp = if speech.dictionaries {
                self.cmd.text_temp.clone()
            } else {
                None
            };
            scope
        };
        self.cmd.text_runtime = Some(Arc::new(TextRuntime::new(snapshot, Arc::new(scope), plan)));
    }

    /// True while this run began in safe mode (forced, persisted or crash-loop). The startup
    /// notices are kept as the indicator; `startup_notices_done` prevents a second announcement.
    pub(crate) fn safe_mode_active(&self) -> bool {
        self.startup_notices
            .iter()
            .any(|n| matches!(n, StartupNotice::SafeMode))
    }

    /// Startup notices wait for the first settings snapshot so that `report.*` can silence them.
    fn flush_startup_notices(&mut self, fx: &mut ReaderEffects) {
        self.startup_notices_done = true;
        let notices = self.startup_notices.clone();
        for notice in notices {
            match notice {
                StartupNotice::Restart {
                    unclean,
                    report_written,
                } => {
                    let speak = match self.cmd.effective.report.restart {
                        gorca_config::RestartReport::Off => false,
                        gorca_config::RestartReport::Once => unclean,
                        gorca_config::RestartReport::Always => true,
                    };
                    if speak {
                        let text = if unclean && report_written {
                            t(M::RestartAfterError).to_owned()
                        } else {
                            t(M::Restart).to_owned()
                        };
                        self.announce(&text, fx);
                    }
                }
                StartupNotice::SafeMode => {
                    if self.cmd.effective.report.safe_mode {
                        self.announce(t(M::SafeModeEntry), fx);
                    }
                }
            }
        }
        for notice in std::mem::take(&mut self.startup_plugin_notices) {
            self.speak_plugin_notice(notice, fx);
        }
    }

    /// Pass-next-key ends on the first non-modifier press, or after the timeout.
    pub(crate) fn pass_key_seen(&mut self, intent: &KeyIntent, fx: &mut ReaderEffects) {
        if let Mode::PassThrough {
            scope: PassScope::OneKey,
            ..
        } = self.mode
            && intent.kind == PressKind::Press
            && !is_modifier_keysym(intent.event.keysym)
            && !self.keys.modifiers.contains(&intent.event.keysym)
        {
            self.cmd.pass_deadline = None;
            self.on_mode(ModeMsg::EndPassThrough, fx);
        }
    }

    pub(crate) fn pass_timer(&mut self, now: Instant, fx: &mut ReaderEffects) {
        match self.cmd.pass_deadline {
            Some(d) if now >= d => {
                self.cmd.pass_deadline = None;
                if matches!(self.mode, Mode::PassThrough { .. }) {
                    self.on_mode(ModeMsg::EndPassThrough, fx);
                    self.say(t(M::PassCancelled), fx);
                }
            }
            Some(d) => fx.push(ReaderEffect::ArmTimer(d)),
            None => {}
        }
    }
}

/// "gorca control T": the modifiers, then the key.
pub(crate) fn key_description(intent: &KeyIntent) -> String {
    use gorca_input_api::{KeyRef, Modifiers};
    if let Some(c) = intent.chord
        && let KeyRef::Brl(key) = c.key
    {
        return key.chord();
    }
    let mut parts: Vec<String> = Vec::new();
    let m = intent.chord.map_or(intent.event.modifiers, |c| c.mods);
    if m.contains(Modifiers::GORCA) {
        parts.push(t(M::ModGorca).to_owned());
    }
    if m.contains(Modifiers::CONTROL) {
        parts.push(t(M::ModControl).to_owned());
    }
    if m.contains(Modifiers::MOD1) {
        parts.push(t(M::ModAlt).to_owned());
    }
    if m.contains(Modifiers::MOD4) {
        parts.push(t(M::ModSuper).to_owned());
    }
    if m.contains(Modifiers::SHIFT) {
        parts.push(t(M::ModShift).to_owned());
    }
    parts.push(spoken_key_name(intent.event.keysym, intent.event.unichar));
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_input_api::{ChordKey, KeyClass, KeyEvent, KeyRef, Modifiers};

    fn intent(keysym: u32, mods: Modifiers) -> KeyIntent {
        KeyIntent {
            event: KeyEvent {
                keycode: 28,
                keysym,
                unichar: keysym,
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            kind: PressKind::Press,
            class: KeyClass::Swallowed,
            repeat: 1,
            chord: Some(ChordKey {
                mods,
                key: KeyRef::Code(28),
            }),
            epoch: Epoch(1),
            at: Instant::now(),
        }
    }

    #[test]
    fn key_descriptions_list_modifiers_in_a_fixed_order() {
        assert_eq!(key_description(&intent(0x74, Modifiers::GORCA)), "gorca T");
        assert_eq!(
            key_description(&intent(
                0x74,
                Modifiers::GORCA | Modifiers::SHIFT | Modifiers::CONTROL
            )),
            "gorca control shift T"
        );
        assert_eq!(key_description(&intent(0xffc9, Modifiers::empty())), "f 12");
    }

    #[test]
    fn braille_chords_are_described_with_the_brl_prefix() {
        let mut i = intent(0, Modifiers::empty());
        i.event.keysym = 0;
        i.event.unichar = 0;
        i.chord = Some(ChordKey {
            mods: Modifiers::BRAILLE,
            key: KeyRef::Brl(gorca_braille::BrailleKey::PanLeft),
        });
        assert_eq!(key_description(&i), "brl+pan_left");
        let _ru = gorca_i18n::scoped(gorca_i18n::Lang::Ru);
        assert_eq!(key_description(&i), "brl+pan_left");
    }

    #[test]
    fn key_descriptions_are_said_in_the_ui_language() {
        let _ru = gorca_i18n::scoped(gorca_i18n::Lang::Ru);
        assert_eq!(
            key_description(&intent(
                0x74,
                Modifiers::GORCA | Modifiers::SHIFT | Modifiers::CONTROL
            )),
            "горка контрол шифт T"
        );
        assert_eq!(
            key_description(&intent(0xffc9, Modifiers::empty())),
            "эф 12"
        );
        assert_eq!(key_description(&intent(0x20, Modifiers::empty())), "пробел");
    }

    #[test]
    fn counted_messages_use_the_russian_plural_forms() {
        let _ru = gorca_i18n::scoped(gorca_i18n::Lang::Ru);
        let say = |n: usize| gorca_i18n::msg!(SettingsProblems, n = n);
        assert_eq!(say(1), "в настройках 1 проблема");
        assert_eq!(say(3), "в настройках 3 проблемы");
        assert_eq!(say(5), "в настройках 5 проблем");
        assert_eq!(say(21), "в настройках 21 проблема");
        let _en = gorca_i18n::scoped(gorca_i18n::Lang::En);
        assert_eq!(
            gorca_i18n::msg!(SettingsProblems, n = 1usize),
            "1 settings problem"
        );
        assert_eq!(
            gorca_i18n::msg!(SettingsProblems, n = 2usize),
            "2 settings problems"
        );
    }
}
