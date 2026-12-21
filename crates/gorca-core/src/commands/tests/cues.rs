// SPDX-License-Identifier: GPL-3.0-or-later
//! Cue/word feedback through the Reader (ADR-0017 section 2.9: CU-4, CU-5, CU-6, CU-8).

use super::*;

use gorca_config::{IndentationReport, SoundMode};
use gorca_output_api::{CueCaps, CueError, CueId, CueSink};
use std::sync::Arc;

/// An audible, silent sink: the Reader sees a backend that can play cues.
struct Audible;

impl CueSink for Audible {
    fn caps(&self) -> CueCaps {
        CueCaps {
            overlaps_speech: false,
            audible: true,
        }
    }

    fn play(&self, _cue: CueId) -> Result<(), CueError> {
        Ok(())
    }
}

fn audible(f: &mut Fx) {
    f.reader.cues = crate::feedback::CueSlot(Some(Arc::new(Audible)));
}

fn cues(fx: &ReaderEffects) -> Vec<CueId> {
    fx.iter()
        .filter_map(|e| match e {
            ReaderEffect::Cue(c) => Some(*c),
            ReaderEffect::Speak(_)
            | ReaderEffect::PreviewVoice { .. }
            | ReaderEffect::Fetch { .. }
            | ReaderEffect::Demand { .. }
            | ReaderEffect::FocusSettled { .. }
            | ReaderEffect::QueryActiveWindowFocus
            | ReaderEffect::ArmTimer(_)
            | ReaderEffect::SetGrabSet(_)
            | ReaderEffect::Pointer(_)
            | ReaderEffect::PointerAt(_)
            | ReaderEffect::SpeechCtl(_)
            | ReaderEffect::Config(_)
            | ReaderEffect::Daemon(_)
            | ReaderEffect::ReviewNav { .. }
            | ReaderEffect::ReviewBuild(_)
            | ReaderEffect::ReviewRevalidate { .. }
            | ReaderEffect::ReviewStatusBar { .. }
            | ReaderEffect::ReviewAct { .. }
            | ReaderEffect::Web(_)
            | ReaderEffect::Desktop(_)
            | ReaderEffect::Clipboard(_)
            | ReaderEffect::Braille(_)
            | ReaderEffect::TextFetch { .. }
            | ReaderEffect::SayAllChunk { .. } => None,
        })
        .collect()
}

/// Position of the first `Speak` and the first `Cue` effect, for step order assertions.
fn order(fx: &ReaderEffects) -> (Option<usize>, Option<usize>) {
    let mut speak = None;
    let mut cue = None;
    for (i, e) in fx.iter().enumerate() {
        if matches!(e, ReaderEffect::Speak(_)) && speak.is_none() {
            speak = Some(i);
        } else if matches!(e, ReaderEffect::Cue(_)) && cue.is_none() {
            cue = Some(i);
        }
    }
    (speak, cue)
}

const CAPS: u32 = 0xffe5;

fn caps_msg(class: KeyClass, mods: Modifiers, epoch: u64) -> ReaderMsg {
    ReaderMsg::Key(KeyIntent {
        class,
        event: KeyEvent {
            keycode: 66,
            keysym: CAPS,
            unichar: 0,
            modifiers: mods,
            pressed: true,
        },
        ..intent(CoreCmd::SpeechStop, 1, epoch)
    })
}

fn set_lock_mode(f: &mut Fx, mode: SoundMode) {
    f.reader.cmd.file.sounds.lock_keys = mode;
    f.reader.cmd.republish();
}

#[test]
fn lock_keys_keep_their_words_at_default_and_follow_every_sound_mode() {
    // Default ("speech"): words only, as before.
    let mut f = fixture();
    audible(&mut f);
    let fx = f
        .reader
        .handle(caps_msg(KeyClass::PassToApp, Modifiers::empty(), 1), f.now);
    assert_eq!(spoken(&fx), ["Caps Lock on"]);
    assert!(cues(&fx).is_empty());

    // "both": word first, cue after, in one step.
    set_lock_mode(&mut f, SoundMode::Both);
    let fx = f
        .reader
        .handle(caps_msg(KeyClass::PassToApp, Modifiers::empty(), 2), f.now);
    assert_eq!(spoken(&fx), ["Caps Lock on"]);
    assert_eq!(cues(&fx), [CueId::LockOn]);
    let (s, c) = order(&fx);
    assert!(s.is_some_and(|s| c.is_some_and(|c| s < c)), "{fx:?}");

    // "cue": the cue alone, no word.
    set_lock_mode(&mut f, SoundMode::Cue);
    let fx = f
        .reader
        .handle(caps_msg(KeyClass::PassToApp, Modifiers::LOCK, 3), f.now);
    assert!(spoken(&fx).is_empty());
    assert_eq!(cues(&fx), [CueId::LockOff]);

    // "off": neither.
    set_lock_mode(&mut f, SoundMode::Off);
    let fx = f
        .reader
        .handle(caps_msg(KeyClass::PassToApp, Modifiers::empty(), 4), f.now);
    assert!(spoken(&fx).is_empty());
    assert!(cues(&fx).is_empty());
}

#[test]
fn missing_cues_safe_mode_and_sounds_off_fall_back_to_words() {
    // No audible sink: "cue" and "both" behave as "speech" (CU-4).
    for mode in [SoundMode::Both, SoundMode::Cue] {
        let mut f = fixture();
        set_lock_mode(&mut f, mode);
        let fx = f
            .reader
            .handle(caps_msg(KeyClass::PassToApp, Modifiers::empty(), 1), f.now);
        assert_eq!(spoken(&fx), ["Caps Lock on"], "{mode:?}");
        assert!(cues(&fx).is_empty(), "{mode:?}");
    }
    // `sounds.enabled = false` on an audible sink: same fallback.
    let mut f = fixture();
    audible(&mut f);
    set_lock_mode(&mut f, SoundMode::Cue);
    f.reader.cmd.file.sounds.enabled = false;
    f.reader.cmd.republish();
    let fx = f
        .reader
        .handle(caps_msg(KeyClass::PassToApp, Modifiers::empty(), 1), f.now);
    assert_eq!(spoken(&fx), ["Caps Lock on"]);
    assert!(cues(&fx).is_empty());
    // Safe mode disables cue dispatch even with an audible sink.
    f.reader.cmd.file.sounds.enabled = true;
    f.reader.cmd.republish();
    f.reader.startup_notices = vec![crate::commands::StartupNotice::SafeMode];
    let fx = f
        .reader
        .handle(caps_msg(KeyClass::PassToApp, Modifiers::empty(), 2), f.now);
    assert_eq!(spoken(&fx), ["Caps Lock on"]);
    assert!(cues(&fx).is_empty());
}

#[test]
fn error_notices_follow_the_error_sound_mode() {
    let mut f = fixture();
    f.reader.cmd.file.sounds.error = SoundMode::Cue;
    f.reader.cmd.republish();
    // No audible sink: spoken error.
    let fx = f.control(ControlMsg::Diagnostics(DiagNotice::Failed));
    assert_eq!(spoken(&fx).len(), 1);
    assert!(cues(&fx).is_empty());

    audible(&mut f);
    let fx = f.control(ControlMsg::Diagnostics(DiagNotice::Failed));
    assert!(spoken(&fx).is_empty());
    assert_eq!(cues(&fx), [CueId::Error]);

    f.reader.cmd.file.sounds.error = SoundMode::Both;
    f.reader.cmd.republish();
    let fx = f.control(ControlMsg::Diagnostics(DiagNotice::Failed));
    assert_eq!(spoken(&fx).len(), 1);
    assert_eq!(cues(&fx), [CueId::Error]);
    let (s, c) = order(&fx);
    assert!(s.is_some_and(|s| c.is_some_and(|c| s < c)));

    f.reader.cmd.file.sounds.error = SoundMode::Off;
    f.reader.cmd.republish();
    let fx = f.control(ControlMsg::Diagnostics(DiagNotice::Failed));
    assert!(spoken(&fx).is_empty());
    assert!(cues(&fx).is_empty());
}

#[test]
fn mode_words_emit_their_cue_in_the_same_step_and_omit_the_word_when_cue_only() {
    use crate::browse::ModeWord;
    let mut f = fixture();
    audible(&mut f);
    f.reader.cmd.file.sounds.mode = SoundMode::Both;
    f.reader.cmd.republish();
    let a = f.reader.mode_announce(ModeWord::Browse);
    assert_eq!(a.word, Some(ModeWord::Browse.words()));
    assert_eq!(a.cue, Some(CueId::ModeBrowse));
    let a = f.reader.mode_announce(ModeWord::Focus);
    assert_eq!(a.cue, Some(CueId::ModeFocus));

    f.reader.cmd.file.sounds.mode = SoundMode::Cue;
    f.reader.cmd.republish();
    let a = f.reader.mode_announce(ModeWord::Browse);
    assert_eq!(a.word, None);
    assert_eq!(a.cue, Some(CueId::ModeBrowse));

    // No audible sink: the word comes back (CU-4), no cue.
    let mut f = fixture();
    f.reader.cmd.file.sounds.mode = SoundMode::Cue;
    f.reader.cmd.republish();
    let a = f.reader.mode_announce(ModeWord::Focus);
    assert_eq!(a.word, Some(ModeWord::Focus.words()));
    assert_eq!(a.cue, None);
}

fn set_caps(f: &mut Fx, names: &[&str]) {
    let mut c = gorca_config::Caps::OFF;
    for n in names {
        assert!(c.add(n), "{n}");
    }
    f.reader.cmd.file.speech.caps = c;
    f.reader.cmd.republish();
}

#[test]
fn the_capital_earcon_rides_in_the_same_step_as_the_letter_speech() {
    let mut f = fixture();
    set_caps(&mut f, &["sound"]);
    // No audible sink: the capital letter is spoken, no cue effect is emitted.
    let letter = |f: &mut Fx, epoch: u64| {
        f.reader.handle(
            ReaderMsg::Key(KeyIntent {
                class: KeyClass::PassToApp,
                event: KeyEvent {
                    keycode: 38,
                    keysym: 0x61,
                    unichar: u32::from('A'),
                    modifiers: Modifiers::SHIFT,
                    pressed: true,
                },
                ..intent(CoreCmd::SpeechStop, 1, epoch)
            }),
            f.now,
        )
    };
    let fx = letter(&mut f, 2);
    assert_eq!(spoken(&fx), ["A"]);
    assert!(cues(&fx).is_empty());

    audible(&mut f);
    let fx = letter(&mut f, 3);
    assert_eq!(spoken(&fx), ["A"]);
    assert_eq!(cues(&fx), [CueId::Capital]);
    let (s, c) = order(&fx);
    assert!(s.is_some_and(|s| c.is_some_and(|c| s < c)), "{fx:?}");

    // Safe mode disables the cue too.
    f.reader.startup_notices = vec![crate::commands::StartupNotice::SafeMode];
    let fx = letter(&mut f, 4);
    assert_eq!(spoken(&fx), ["A"]);
    assert!(cues(&fx).is_empty());
}

#[test]
fn indentation_feedback_follows_its_modes_and_resets_by_scope() {
    use crate::feedback::IndentSource;
    let mut f = fixture();
    audible(&mut f);
    f.reader.cmd.file.report.indentation = IndentationReport::Both;
    f.reader.cmd.file.text.tab_width = 4;
    f.reader.cmd.republish();

    let mut fx = ReaderEffects::new();
    // First indented line: phrase and tone in one step, speech first.
    let n = f
        .reader
        .indent_for_focus(IndentSource::Text, "    hello")
        .expect("first line reports");
    assert_eq!(n.phrase.as_deref(), Some("4 spaces"));
    assert_eq!(n.cue, Some(CueId::Indent(4)));
    f.reader.say_with_indent(Some(n), "hello", &mut fx);
    assert_eq!(spoken(&fx), ["4 spaces hello"]);
    assert_eq!(cues(&fx), [CueId::Indent(4)]);
    let (s, c) = order(&fx);
    assert!(s.is_some_and(|s| c.is_some_and(|c| s < c)));

    // Same columns again: nothing; blank line ignored.
    assert!(
        f.reader
            .indent_for_focus(IndentSource::Text, "    next")
            .is_none()
    );
    assert!(
        f.reader
            .indent_for_focus(IndentSource::Text, "      ")
            .is_none()
    );
    assert!(
        f.reader
            .indent_for_focus(IndentSource::Text, "    next")
            .is_none()
    );
    // Flush line to zero updates the state without a report.
    assert!(
        f.reader
            .indent_for_focus(IndentSource::Text, "flush")
            .is_none()
    );
    // Tab counts as tab_width columns: from zero, a tab reports.
    let n = f
        .reader
        .indent_for_focus(IndentSource::Text, "\tword")
        .expect("change reports");
    assert_eq!(n.phrase.as_deref(), Some("1 tab"));
    assert_eq!(n.cue, Some(CueId::Indent(4)));
    // Over 72 columns: speech even in "both", never a tone.
    let mut long = String::new();
    for _ in 0..73 {
        long.push(' ');
    }
    long.push('x');
    let n = f
        .reader
        .indent_for_focus(IndentSource::Text, &long)
        .expect("change reports");
    assert_eq!(n.phrase.as_deref(), Some("73 spaces"));
    assert_eq!(n.cue, None);

    // Tones only: no phrase, only the tone, unless over 72 columns or cues unavailable.
    f.reader.cmd.file.report.indentation = IndentationReport::Tones;
    f.reader.cmd.republish();
    let n = f
        .reader
        .indent_for_focus(IndentSource::Text, "  two")
        .expect("change reports");
    assert_eq!(n.phrase, None);
    assert_eq!(n.cue, Some(CueId::Indent(2)));
    let n = f
        .reader
        .indent_for_focus(IndentSource::Text, &long)
        .expect("change reports");
    assert_eq!(n.phrase.as_deref(), Some("73 spaces"));
    assert_eq!(n.cue, None);

    let mut no_sink = fixture();
    no_sink.reader.cmd.file.report.indentation = IndentationReport::Tones;
    no_sink.reader.cmd.republish();
    let n = no_sink
        .reader
        .indent_for_focus(IndentSource::Text, "  two")
        .expect("fallback reports");
    assert_eq!(n.phrase.as_deref(), Some("2 spaces"));
    assert_eq!(n.cue, None);

    // Off: nothing at all, and the state resets.
    let mut off = fixture();
    off.reader.cmd.file.report.indentation = IndentationReport::Off;
    off.reader.cmd.republish();
    assert!(
        off.reader
            .indent_for_focus(IndentSource::Text, "    x")
            .is_none()
    );
}

fn progress_snapshot(n: u64, value: Option<&str>) -> Arc<gorca_model::NodeSnapshot> {
    let entry = gorca_model::SemEntry {
        sem: gorca_model::Semantics {
            role: gorca_model::sem::SemRole::ProgressBar,
            text: value.map(|v| {
                Arc::new(gorca_model::sem::SemText {
                    value_text: Some(Arc::from(v)),
                    ..gorca_model::sem::SemText::default()
                })
            }),
            ..gorca_model::Semantics::default()
        },
        name: Some(Arc::from("Loading")),
        ..gorca_model::SemEntry::default()
    };
    let snap = gorca_model::NodeSnapshot::new(
        key(n),
        gorca_model::Freshness::Fresh {
            at: std::time::Instant::now(),
        },
    )
    .with_name(Some(Arc::from("Loading")))
    .with_have(gorca_model::PropMask::PRESENT)
    .with_sem(gorca_model::NodeSem {
        rec: None,
        entry: Some(Arc::new(entry)),
    })
    .with_source(
        gorca_model::Role::ProgressBar,
        gorca_model::StateSet::empty(),
    )
    .with_value(value.map(|v| gorca_model::Value::Text(Arc::from(v))));
    Arc::new(snap)
}

#[test]
fn state_change_progress_speech_keeps_non_percent_and_missing_values() {
    use gorca_config::ProgressReport;
    let mut f = fixture();
    audible(&mut f);
    f.reader.cmd.file.report.progress = ProgressReport::Both;
    f.reader.cmd.republish();
    f.writer.apply(
        gorca_model::SnapshotBatch {
            nodes: vec![progress_snapshot(1, Some("25 percent"))],
            ..Default::default()
        },
        gorca_mirror::ApplyOrigin::Push,
    );
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(1) }),
        f.now,
    );
    let mut reply = |value: Option<&str>, at: std::time::Instant| {
        f.reader.handle(
            ReaderMsg::Reply(QueryReply {
                node: key(1),
                epoch: f.epoch.current(),
                kind: crate::FetchKind::StateChange,
                result: Ok(progress_snapshot(1, value)),
            }),
            at,
        )
    };
    let t0 = f.now;
    // A percentage is reported by the progress tracker (and not twice).
    let fx = reply(Some("40 percent"), t0);
    assert_eq!(spoken(&fx), ["40 percent"], "{:?}", spoken(&fx));
    // A non-percent value falls through to ordinary change speech instead of being suppressed
    // by the progress path (SF-6).
    let fx = reply(Some("High"), t0 + std::time::Duration::from_millis(100));
    assert_eq!(spoken(&fx), ["High"], "{:?}", spoken(&fx));
    // A missing value resets the tracker and follows the ordinary path too (no change word).
    let fx = reply(None, t0 + std::time::Duration::from_millis(200));
    assert!(spoken(&fx).is_empty(), "{:?}", spoken(&fx));
    assert!(cues(&fx).is_empty(), "{:?}", cues(&fx));
    // The tracker was reset, so the next percentage is announced after the rate-limit window.
    let fx = reply(
        Some("70 percent"),
        t0 + std::time::Duration::from_millis(1200),
    );
    assert_eq!(spoken(&fx), ["70 percent"], "{:?}", spoken(&fx));
}
