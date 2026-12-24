// SPDX-License-Identifier: GPL-3.0-or-later
//! Cue/word feedback decisions and the indentation tracker (ADR-0017 section 2.9, S-7).
//!
//! The Reader turns `[sounds]` modes (`speech | both | cue | off`), `report.indentation` and
//! `speech.caps` into a word, a `ReaderEffect::Cue` or both in one step. A cue that cannot be
//! played (no sink, `--no-cues`, a backend without cue support, safe mode, `sounds.enabled =
//! false`) falls back to the word, so the user is never left without an answer (CU-4, PR-12).

use std::sync::Arc;

use gorca_config::{IndentationReport, ProgressReport, SoundMode};
use gorca_i18n::{Lang, MsgId as M, tf_in};
use gorca_model::{DocId, NodeKey, Prio, Segment, SegmentKind, Utterance};
use gorca_output_api::{CueId, CueSink};

use crate::browse::ModeWord;
use crate::mode::Mode;
use crate::reader::{Reader, ReaderEffect, ReaderEffects};

/// The installed cue sink, when the runtime wired one. The `Debug` impl reports only whether a
/// sink is installed (`dyn CueSink` has no `Debug`).
#[derive(Clone, Default)]
pub(crate) struct CueSlot(pub(crate) Option<Arc<dyn CueSink>>);

impl std::fmt::Debug for CueSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CueSlot")
            .field("installed", &self.0.is_some())
            .finish()
    }
}

/// What one event should produce: the spoken word and/or a cue.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Plan {
    pub speech: bool,
    pub cue: bool,
}

/// Whether cue dispatch can play anything right now: the master switch, safe mode and the active
/// sink's negotiated capabilities.
pub(crate) fn cues_available(enabled: bool, safe_mode: bool, sink_audible: bool) -> bool {
    enabled && !safe_mode && sink_audible
}

/// Effective plan for a `[sounds]` mode. Without playable cues `cue` and `both` behave as
/// `speech`; `off` stays silent.
pub(crate) fn sound_plan(mode: SoundMode, cues_available: bool) -> Plan {
    match mode {
        SoundMode::Speech => Plan {
            speech: true,
            cue: false,
        },
        SoundMode::Both => Plan {
            speech: true,
            cue: cues_available,
        },
        SoundMode::Cue => Plan {
            speech: !cues_available,
            cue: cues_available,
        },
        SoundMode::Off => Plan::default(),
    }
}

/// Effective plan for indentation reporting. `columns > 72` uses speech even in `tones`
/// (NVDA rule); `tones` and `both` fall back to speech without playable cues.
pub(crate) fn indent_plan(mode: IndentationReport, cues_available: bool, columns: u32) -> Plan {
    let mode = match (mode, cues_available) {
        (IndentationReport::Tones | IndentationReport::Both, false) => IndentationReport::Speech,
        (m, _) => m,
    };
    match mode {
        IndentationReport::Off => Plan::default(),
        IndentationReport::Speech => Plan {
            speech: true,
            cue: false,
        },
        IndentationReport::Tones | IndentationReport::Both if columns > 72 => Plan {
            speech: true,
            cue: false,
        },
        IndentationReport::Tones => Plan {
            speech: false,
            cue: true,
        },
        IndentationReport::Both => Plan {
            speech: true,
            cue: true,
        },
    }
}

/// Effective plan for progress reporting. `tone` and `both` fall back to speech without playable
/// cues.
pub(crate) fn progress_plan(mode: ProgressReport, cues_available: bool) -> Plan {
    let mode = match (mode, cues_available) {
        (ProgressReport::Tone | ProgressReport::Both, false) => ProgressReport::Speech,
        (m, _) => m,
    };
    match mode {
        ProgressReport::Off => Plan::default(),
        ProgressReport::Speech => Plan {
            speech: true,
            cue: false,
        },
        ProgressReport::Tone => Plan {
            speech: false,
            cue: true,
        },
        ProgressReport::Both => Plan {
            speech: true,
            cue: true,
        },
    }
}

/// The tone bucket of an indentation column count (0..=47).
pub(crate) fn indent_tone(columns: u32) -> CueId {
    CueId::Indent(u8::try_from(columns.min(47)).unwrap_or(47))
}

/// The tone bucket of a progress percentage (0..=100 -> 0..=9).
pub(crate) fn progress_tone(percent: u8) -> CueId {
    CueId::ProgressTick((percent.min(100) / 10).min(9))
}

/// Deterministic precedence when one Reader step has several cue candidates (ADR-0017 AC1/CU-8):
/// a mode change, then error/lock notices, then the capital earcon, then progress, then
/// indentation and the remaining informational cues. The lower number wins; ties keep the first.
pub(crate) fn cue_priority(cue: CueId) -> u8 {
    match cue {
        CueId::ModeBrowse | CueId::ModeFocus => 0,
        CueId::Error | CueId::Confirm | CueId::LockOn | CueId::LockOff => 1,
        CueId::Capital => 2,
        CueId::ProgressTick(_) => 3,
        CueId::Indent(_) => 4,
        CueId::Boundary
        | CueId::Busy
        | CueId::AddonKeysOn
        | CueId::AddonKeysOff
        | CueId::InputPinned
        | CueId::Actions => 5,
    }
}

/// Coalesce candidate cues of one step into the single cue AC1 allows (the highest priority).
pub(crate) fn coalesce_cue(cues: impl IntoIterator<Item = CueId>) -> Option<CueId> {
    let mut best: Option<(u8, CueId)> = None;
    for cue in cues {
        let rank = cue_priority(cue);
        if best.is_none_or(|(b, _)| rank < b) {
            best = Some((rank, cue));
        }
    }
    best.map(|(_, cue)| cue)
}

/// Leave at most one `ReaderEffect::Cue` in one Reader step: the highest-priority candidate at
/// its original position (so the speech of the step still precedes it).
pub(crate) fn coalesce_cues(fx: &mut ReaderEffects) {
    let mut best: Option<(u8, usize)> = None;
    for (index, effect) in fx.iter().enumerate() {
        if let ReaderEffect::Cue(cue) = effect {
            let rank = cue_priority(*cue);
            if best.is_none_or(|(b, _)| rank < b) {
                best = Some((rank, index));
            }
        }
    }
    let Some((_, keep)) = best else { return };
    let mut index = 0usize;
    fx.retain(|effect| {
        let this = index;
        index += 1;
        !matches!(effect, ReaderEffect::Cue(_)) || this == keep
    });
}

/// The mode announcement: the word (when speech is requested) and the cue (when a cue is
/// requested). The caller emits both in the same Reader step, speech first.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct ModeAnnounce {
    pub word: Option<&'static str>,
    pub cue: Option<CueId>,
}

/// The indentation report for one line: an optional localized phrase and an optional tone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IndentNotice {
    pub phrase: Option<String>,
    pub cue: Option<CueId>,
}

impl IndentNotice {
    /// Put the phrase in front of the line utterance (the caller pushes the utterance first).
    pub(crate) fn prepend(&self, u: &mut Utterance) {
        if let Some(p) = &self.phrase {
            u.segments
                .insert(0, Segment::new(Arc::from(p.as_str()), SegmentKind::Said));
        }
    }

    /// Push the tone, if any, after the utterance.
    pub(crate) fn push_cue(&self, fx: &mut ReaderEffects) {
        if let Some(c) = self.cue {
            fx.push(ReaderEffect::Cue(c));
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum IndentSource {
    Text,
    Terminal,
    Review,
    Web,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum ModeKind {
    Focus,
    Browse,
    Review,
    PassThrough,
    InputHelp,
    Chooser,
    Prompt,
    Map,
}

fn mode_kind(mode: Mode) -> ModeKind {
    match mode {
        Mode::Focus => ModeKind::Focus,
        Mode::Browse { .. } => ModeKind::Browse,
        Mode::Review { .. } => ModeKind::Review,
        Mode::PassThrough { .. } => ModeKind::PassThrough,
        Mode::InputHelp { .. } => ModeKind::InputHelp,
        Mode::Chooser { .. } => ModeKind::Chooser,
        Mode::Prompt { .. } => ModeKind::Prompt,
        Mode::Map { .. } => ModeKind::Map,
    }
}

/// What resets the indentation state: a different focus node, document, source or mode kind.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct IndentScope {
    source: IndentSource,
    node: Option<NodeKey>,
    doc: Option<DocId>,
    mode: ModeKind,
}

impl IndentScope {
    pub(crate) fn new(
        source: IndentSource,
        node: Option<NodeKey>,
        doc: Option<DocId>,
        mode: Mode,
    ) -> Self {
        Self {
            source,
            node,
            doc,
            mode: mode_kind(mode),
        }
    }
}

/// The last reported indentation of the current scope. Blank lines and unchanged columns are
/// ignored (CU-6).
#[derive(Debug, Default)]
pub(crate) struct IndentState {
    scope: Option<IndentScope>,
    columns: Option<u32>,
}

/// The measured change of one line.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct IndentChange {
    pub columns: u32,
    pub spaces: u32,
    pub tabs: u32,
}

impl IndentState {
    /// Measure `line`; return the new indentation only when it changed, the line is not blank and
    /// the indentation is non-zero.
    pub(crate) fn observe(
        &mut self,
        scope: IndentScope,
        line: &str,
        tab_width: u8,
    ) -> Option<IndentChange> {
        if self.scope != Some(scope) {
            self.scope = Some(scope);
            self.columns = None;
        }
        let m = gorca_text::indent::measure(line, tab_width);
        if m.blank {
            return None;
        }
        if self.columns == Some(m.columns) {
            return None;
        }
        self.columns = Some(m.columns);
        (m.columns > 0).then_some(IndentChange {
            columns: m.columns,
            spaces: m.spaces,
            tabs: m.tabs,
        })
    }

    pub(crate) fn reset(&mut self) {
        self.scope = None;
        self.columns = None;
    }
}

/// "4 spaces", "1 tab", "2 tabs, 1 space" in `lang` (the existing `text-indent-*` messages).
pub(crate) fn indent_phrase(lang: Lang, spaces: u32, tabs: u32) -> Option<String> {
    let s = (spaces > 0).then(|| {
        tf_in(
            lang,
            M::TextIndentSpaces,
            &[("n", u64::from(spaces).into())],
        )
    });
    let t = (tabs > 0).then(|| tf_in(lang, M::TextIndentTabs, &[("n", u64::from(tabs).into())]));
    let parts: Vec<String> = [s, t].into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

impl Reader {
    /// Can a cue be heard right now? Used for the CU-4 fallback to words.
    pub(crate) fn cues_available(&self) -> bool {
        let audible = self
            .cues
            .0
            .as_ref()
            .is_some_and(|sink: &Arc<dyn CueSink>| sink.caps().audible);
        cues_available(
            self.cmd.effective.sounds.enabled,
            self.safe_mode_active(),
            audible,
        )
    }

    /// The mode word/cue for a browse/focus switch under `sounds.mode`.
    pub(crate) fn mode_announce(&self, w: ModeWord) -> ModeAnnounce {
        let plan = sound_plan(self.cmd.effective.sounds.mode, self.cues_available());
        ModeAnnounce {
            word: plan.speech.then_some(w.words()),
            cue: plan.cue.then_some(match w {
                ModeWord::Browse => CueId::ModeBrowse,
                ModeWord::Focus => CueId::ModeFocus,
            }),
        }
    }

    /// The capital earcon for an utterance containing a `Capital` segment, when `speech.caps`
    /// asks for `sound` and cue dispatch is enabled. The lane drops it unless the backend
    /// overlaps speech (CU-5).
    pub(crate) fn capital_cue(&self, u: &Utterance) -> Option<CueId> {
        if !self.cmd.effective.speech.caps.sound || !self.cues_available() {
            return None;
        }
        u.segments
            .iter()
            .any(|s| s.kind == SegmentKind::Capital)
            .then_some(CueId::Capital)
    }

    /// Speak/announce `text` and/or emit `cue` according to a `[sounds]` mode.
    pub(crate) fn emit_sound(
        &mut self,
        mode: SoundMode,
        cue: CueId,
        text: &str,
        announce: bool,
        fx: &mut ReaderEffects,
    ) {
        let plan = sound_plan(mode, self.cues_available());
        if plan.speech {
            if announce {
                self.announce(text, fx);
            } else {
                self.say(text, fx);
            }
        }
        if plan.cue {
            fx.push(ReaderEffect::Cue(cue));
        }
    }

    /// An error notice (unavailable command, application not responding, failed search): word
    /// and/or `CueId::Error` per `sounds.error`. Interrupts like `say`.
    pub(crate) fn say_error(&mut self, text: &str, fx: &mut ReaderEffects) {
        let mode = self.cmd.effective.sounds.error;
        self.emit_sound(mode, CueId::Error, text, false, fx);
    }

    /// An error notice that no key caused: survives the next focus change.
    pub(crate) fn announce_error(&mut self, text: &str, fx: &mut ReaderEffects) {
        let mode = self.cmd.effective.sounds.error;
        self.emit_sound(mode, CueId::Error, text, true, fx);
    }

    /// A notice built with default `Message` priority (not interrupting, not surviving): the
    /// speech side of a mode with `plan.speech`, plus `cue` when the plan has it.
    pub(crate) fn emit_sound_message(
        &mut self,
        mode: SoundMode,
        cue: CueId,
        text: &str,
        fx: &mut ReaderEffects,
    ) {
        let plan = sound_plan(mode, self.cues_available());
        if plan.speech {
            let id = self.utt_id();
            let u = crate::present::message(text, id, self.epoch.current());
            fx.push(ReaderEffect::Speak(crate::SpeechIntent { utterance: u }));
        }
        if plan.cue {
            fx.push(ReaderEffect::Cue(cue));
        }
    }

    /// Measure a presented line and decide its indentation phrase/cue. `None` when the line is
    /// blank, the indentation did not change, or the report is off.
    pub(crate) fn indent_notice(&mut self, scope: IndentScope, line: &str) -> Option<IndentNotice> {
        if self.cmd.effective.report.indentation == IndentationReport::Off {
            self.indent.reset();
            return None;
        }
        let change = self
            .indent
            .observe(scope, line, self.cmd.effective.text.tab_width)?;
        let plan = indent_plan(
            self.cmd.effective.report.indentation,
            self.cues_available(),
            change.columns,
        );
        if !plan.speech && !plan.cue {
            return None;
        }
        let phrase = if plan.speech {
            let lang = Lang::from_code(&self.cmd.effective.speech.language);
            indent_phrase(lang, change.spaces, change.tabs)
        } else {
            None
        };
        let cue = plan.cue.then(|| indent_tone(change.columns));
        Some(IndentNotice { phrase, cue })
    }

    /// Measure `line` for the current focus, mode and document (ADR-0017 CU-6).
    pub(crate) fn indent_for_focus(
        &mut self,
        source: IndentSource,
        line: &str,
    ) -> Option<IndentNotice> {
        let node = self.current_node();
        let doc = self.web.as_ref().and_then(|b| b.mode.doc());
        let scope = IndentScope::new(source, node, doc, self.mode);
        self.indent_notice(scope, line)
    }

    /// Measure `line` for an explicit source node (a tracked terminal), current mode/document.
    pub(crate) fn indent_for_node(
        &mut self,
        source: IndentSource,
        node: Option<NodeKey>,
        line: &str,
    ) -> Option<IndentNotice> {
        let doc = self.web.as_ref().and_then(|b| b.mode.doc());
        let scope = IndentScope::new(source, node, doc, self.mode);
        self.indent_notice(scope, line)
    }

    /// Speak `text` (an interrupting plain message, like `say`) with an indentation phrase in
    /// front and its tone after the speech.
    pub(crate) fn say_with_indent(
        &mut self,
        notice: Option<IndentNotice>,
        text: &str,
        fx: &mut ReaderEffects,
    ) {
        let id = self.utt_id();
        let mut u = crate::present::message(text, id, self.epoch.current());
        u.prio = Prio::Interrupt;
        if let Some(n) = &notice {
            n.prepend(&mut u);
        }
        fx.push(ReaderEffect::Speak(crate::SpeechIntent { utterance: u }));
        if let Some(n) = notice {
            n.push_cue(fx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_mode_matrix_covers_every_value_and_sink_state() {
        // With cues: speech/both/cue/off behave as named.
        assert_eq!(
            sound_plan(SoundMode::Speech, true),
            Plan {
                speech: true,
                cue: false
            }
        );
        assert_eq!(
            sound_plan(SoundMode::Both, true),
            Plan {
                speech: true,
                cue: true
            }
        );
        assert_eq!(
            sound_plan(SoundMode::Cue, true),
            Plan {
                speech: false,
                cue: true
            }
        );
        assert_eq!(sound_plan(SoundMode::Off, true), Plan::default());
        // Without cues: cue and both fall back to speech; off stays silent.
        for mode in [SoundMode::Speech, SoundMode::Both, SoundMode::Cue] {
            let p = sound_plan(mode, false);
            assert!(p.speech && !p.cue, "{mode:?}");
        }
        assert_eq!(sound_plan(SoundMode::Off, false), Plan::default());
    }

    #[test]
    fn simultaneous_cues_coalesce_by_the_documented_precedence() {
        // Priority: mode > error/lock > capital > progress > indent > informational.
        assert_eq!(
            coalesce_cue([CueId::Indent(4), CueId::ModeFocus]),
            Some(CueId::ModeFocus),
            "mode + indent"
        );
        assert_eq!(
            coalesce_cue([CueId::Capital, CueId::Indent(4)]),
            Some(CueId::Capital),
            "terminal indent + capital"
        );
        assert_eq!(
            coalesce_cue([CueId::Capital, CueId::ModeBrowse]),
            Some(CueId::ModeBrowse),
            "mode + capital"
        );
        assert_eq!(
            coalesce_cue([CueId::ProgressTick(4), CueId::Capital]),
            Some(CueId::Capital)
        );
        assert_eq!(
            coalesce_cue([CueId::AddonKeysOn, CueId::ProgressTick(4)]),
            Some(CueId::ProgressTick(4))
        );
        assert_eq!(
            coalesce_cue([CueId::Error, CueId::ModeFocus]),
            Some(CueId::ModeFocus)
        );
        // Ties keep the first candidate.
        assert_eq!(
            coalesce_cue([CueId::Boundary, CueId::Busy]),
            Some(CueId::Boundary)
        );
        assert_eq!(coalesce_cue([]), None);

        // A Reader step keeps at most one Cue, at its original position after the speech.
        let mut fx = ReaderEffects::default();
        fx.push(ReaderEffect::Cue(CueId::Indent(4)));
        fx.push(ReaderEffect::Cue(CueId::ModeFocus));
        fx.push(ReaderEffect::Cue(CueId::Capital));
        coalesce_cues(&mut fx);
        assert_eq!(fx.len(), 1);
        assert!(matches!(fx[0], ReaderEffect::Cue(CueId::ModeFocus)));

        let mut fx = ReaderEffects::default();
        fx.push(ReaderEffect::ArmTimer(std::time::Instant::now()));
        fx.push(ReaderEffect::Cue(CueId::Indent(4)));
        fx.push(ReaderEffect::Cue(CueId::Capital));
        coalesce_cues(&mut fx);
        assert_eq!(fx.len(), 2);
        assert!(matches!(fx[1], ReaderEffect::Cue(CueId::Capital)));
    }

    #[test]
    fn cues_availability_needs_all_three_conditions() {
        assert!(cues_available(true, false, true));
        assert!(!cues_available(false, false, true));
        assert!(!cues_available(true, true, true));
        assert!(!cues_available(true, false, false));
    }

    #[test]
    fn indentation_plan_matrix_includes_the_72_column_rule_and_fallback() {
        let p = |m, c, cols| indent_plan(m, c, cols);
        assert_eq!(p(IndentationReport::Off, true, 4), Plan::default());
        assert_eq!(p(IndentationReport::Off, true, 80), Plan::default());
        assert_eq!(
            p(IndentationReport::Speech, true, 4),
            Plan {
                speech: true,
                cue: false
            }
        );
        assert_eq!(
            p(IndentationReport::Tones, true, 4),
            Plan {
                speech: false,
                cue: true
            }
        );
        assert_eq!(
            p(IndentationReport::Both, true, 4),
            Plan {
                speech: true,
                cue: true
            }
        );
        // Over 72 columns: speech even in tones, never a tone.
        for mode in [
            IndentationReport::Speech,
            IndentationReport::Tones,
            IndentationReport::Both,
        ] {
            assert_eq!(
                p(mode, true, 73),
                Plan {
                    speech: true,
                    cue: false
                },
                "{mode:?}"
            );
        }
        assert!(p(IndentationReport::Both, true, 72).cue);
        // Without playable cues tones/both fall back to speech.
        for mode in [IndentationReport::Tones, IndentationReport::Both] {
            assert_eq!(
                p(mode, false, 4),
                Plan {
                    speech: true,
                    cue: false
                },
                "{mode:?}"
            );
        }
        assert_eq!(p(IndentationReport::Off, false, 4), Plan::default());
    }

    #[test]
    fn progress_plan_matrix_and_tone_buckets() {
        for (mode, cues, speech, cue) in [
            (ProgressReport::Off, true, false, false),
            (ProgressReport::Off, false, false, false),
            (ProgressReport::Speech, true, true, false),
            (ProgressReport::Speech, false, true, false),
            (ProgressReport::Tone, true, false, true),
            (ProgressReport::Tone, false, true, false),
            (ProgressReport::Both, true, true, true),
            (ProgressReport::Both, false, true, false),
        ] {
            let p = progress_plan(mode, cues);
            assert_eq!((p.speech, p.cue), (speech, cue), "{mode:?} cues={cues}");
        }
        assert_eq!(progress_tone(0), CueId::ProgressTick(0));
        assert_eq!(progress_tone(9), CueId::ProgressTick(0));
        assert_eq!(progress_tone(10), CueId::ProgressTick(1));
        assert_eq!(progress_tone(99), CueId::ProgressTick(9));
        assert_eq!(progress_tone(100), CueId::ProgressTick(9));
        assert_eq!(progress_tone(255), CueId::ProgressTick(9));
    }

    #[test]
    fn indentation_state_ignores_blanks_and_repeats_and_resets_on_scope_change() {
        let nk = NodeKey {
            app: gorca_model::AppId {
                connector: gorca_model::ConnectorId(1),
                serial: 1,
            },
            local: gorca_model::LocalId(1),
        };
        let scope = IndentScope::new(IndentSource::Text, Some(nk), None, Mode::Focus);
        let other_doc = IndentScope::new(IndentSource::Web, None, Some(DocId(2)), Mode::Focus);
        let mut s = IndentState::default();
        // First indented line reports.
        assert_eq!(
            s.observe(scope, "    hello", 8),
            Some(IndentChange {
                columns: 4,
                spaces: 4,
                tabs: 0
            })
        );
        // Same columns again: nothing.
        assert_eq!(s.observe(scope, "    next", 8), None);
        // Blank line ignored, state unchanged.
        assert_eq!(s.observe(scope, "      \n", 8), None);
        assert_eq!(s.observe(scope, "    still", 8), None);
        // Change reports; zero indentation updates state but says nothing.
        assert_eq!(
            s.observe(scope, "\tword", 8),
            Some(IndentChange {
                columns: 8,
                spaces: 0,
                tabs: 1
            })
        );
        assert_eq!(s.observe(scope, "flush", 8), None);
        // Back to 8 now that the last was 0: reports again.
        assert_eq!(
            s.observe(scope, "\tword", 8),
            Some(IndentChange {
                columns: 8,
                spaces: 0,
                tabs: 1
            })
        );
        // A new scope resets: the same columns report again.
        assert_eq!(
            s.observe(other_doc, "\tword", 8),
            Some(IndentChange {
                columns: 8,
                spaces: 0,
                tabs: 1
            })
        );
        // Changing tab_width changes the columns.
        assert_eq!(
            s.observe(other_doc, "\tword", 4),
            Some(IndentChange {
                columns: 4,
                spaces: 0,
                tabs: 1
            })
        );
        s.reset();
        assert_eq!(
            s.observe(other_doc, "\tword", 4),
            Some(IndentChange {
                columns: 4,
                spaces: 0,
                tabs: 1
            })
        );
    }

    #[test]
    fn indentation_phrases_use_the_catalog_language() {
        assert_eq!(indent_phrase(Lang::En, 4, 0).as_deref(), Some("4 spaces"));
        assert_eq!(indent_phrase(Lang::En, 1, 0).as_deref(), Some("1 space"));
        assert_eq!(
            indent_phrase(Lang::En, 2, 1).as_deref(),
            Some("2 spaces, 1 tab")
        );
        assert_eq!(indent_phrase(Lang::Ru, 5, 0).as_deref(), Some("5 пробелов"));
        assert_eq!(indent_phrase(Lang::En, 0, 0), None);
    }
}
