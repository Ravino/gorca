// SPDX-License-Identifier: GPL-3.0-or-later
//! Handler tests: every implemented command, driven through `Reader::handle` (CR-1).

use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_config::{Overlay, Presets, load};
use gorca_input_api::{CmdId, KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind};
use gorca_mirror::{MirrorWriter, mirror};
use gorca_model::{
    AppId, ConnectorId, Epoch, Freshness, LocalId, NodeKey, NodeSnapshot, Role, SnapshotBatch,
    StateSet,
};
use gorca_rt::EpochCell;

use super::*;

mod chooser_prompt;
mod clipboard;
mod cues;
mod experience;
mod input_profile;
mod m7_info;
mod map;
mod mouse;
mod onboarding;
mod preview;
mod profiles;
mod quick;
use crate::directory::MirrorDirectory;
use crate::mode::{BaseMode, Mode, ModeKeys};
use crate::reader::{QueryReply, Reader, ReaderEffect, ReaderEffects, ReaderMsg};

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

fn snap(n: u64, role: Role, name: &str, parent: Option<u64>) -> Arc<NodeSnapshot> {
    Arc::new(
        NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
            .with_name(Some(Arc::from(name)))
            .with_parent(parent.map(key))
            .with_have(gorca_model::PropMask::PRESENT)
            .with_test_source(role, StateSet::empty()),
    )
}

#[derive(Debug)]
struct FixedClock;

impl WallClock for FixedClock {
    fn now(&self) -> LocalTime {
        LocalTime {
            year: 2026,
            month: 10,
            day: 13,
            weekday: 1,
            hour: 14,
            minute: 5,
        }
    }
}

struct Fx {
    reader: Reader,
    writer: MirrorWriter,
    epoch: Arc<EpochCell>,
    now: Instant,
}

fn fixture() -> Fx {
    fixture_with_representation(crate::representation::RepresentationRuntime::off())
}

fn fixture_with_representation(representation: crate::representation::RepresentationRuntime) -> Fx {
    let epoch = Arc::new(EpochCell::new());
    let dir = Arc::new(MirrorDirectory::new());
    let (writer, handle) = mirror();
    dir.insert(app(), &handle);
    let reader = Reader::new(Arc::clone(&epoch), dir, ModeKeys::default())
        .with_representation(representation)
        .with_wall_clock(Arc::new(FixedClock));
    Fx {
        reader,
        writer,
        epoch,
        now: Instant::now(),
    }
}

fn intent(cmd: CoreCmd, repeat: u8, epoch: u64) -> KeyIntent {
    KeyIntent {
        event: KeyEvent {
            keycode: 28,
            keysym: 0x74,
            unichar: 0x74,
            modifiers: Modifiers::empty(),
            pressed: true,
        },
        kind: PressKind::Press,
        class: KeyClass::Command(cmd.id()),
        repeat,
        chord: None,
        epoch: Epoch(epoch),
        at: Instant::now(),
    }
}

impl Fx {
    fn run(&mut self, cmd: CoreCmd, repeat: u8) -> ReaderEffects {
        let e = self.epoch.advance();
        self.reader
            .handle(ReaderMsg::Key(intent(cmd, repeat, e.0)), self.now)
    }

    fn control(&mut self, m: ControlMsg) -> ReaderEffects {
        self.reader.handle(ReaderMsg::Control(m), self.now)
    }

    fn focus(&mut self, n: u64) {
        self.writer.apply(
            SnapshotBatch {
                nodes: vec![snap(n, Role::Button, "OK", Some(2))],
                ..Default::default()
            },
            gorca_mirror::ApplyOrigin::Push,
        );
        self.reader.handle(
            ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(n) }),
            self.now,
        );
    }
}

fn spoken(fx: &ReaderEffects) -> Vec<String> {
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
            ReaderEffect::Cue(_)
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

fn ctls(fx: &ReaderEffects) -> Vec<SpeechCtl> {
    fx.iter()
        .filter_map(|e| match e {
            ReaderEffect::SpeechCtl(c) => Some(*c),
            ReaderEffect::Speak(_)
            | ReaderEffect::Cue(_)
            | ReaderEffect::PreviewVoice { .. }
            | ReaderEffect::Fetch { .. }
            | ReaderEffect::Demand { .. }
            | ReaderEffect::FocusSettled { .. }
            | ReaderEffect::QueryActiveWindowFocus
            | ReaderEffect::ArmTimer(_)
            | ReaderEffect::SetGrabSet(_)
            | ReaderEffect::Pointer(_)
            | ReaderEffect::PointerAt(_)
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

fn loaded(text: &str, cause: LoadCause) -> Arc<LoadedSettings> {
    let l = load(Some(text), &Presets::builtin());
    let facts = PlatformFacts::default();
    let (mods, dropped) = gorca_modifiers(&l.settings, &facts);
    let problems: Vec<Arc<str>> = l.diags.iter().map(|d| Arc::from(d.to_string())).collect();
    Arc::new(LoadedSettings {
        cause,
        settings: l.settings,
        hash: l.hash,
        problems_hash: gorca_config::diags_hash(&l.diags),
        problems,
        newer_schema: l.newer_schema,
        mode_keys: ModeKeys {
            modifiers: mods,
            ..ModeKeys::default()
        },
        caps_lock_dropped: dropped,
        clock_24h: true,
        profiles: None,
        input_profiles: l.input_profiles,
    })
}

#[test]
fn every_implemented_command_does_something() {
    for cmd in CoreCmd::ALL {
        if !cmd.is_implemented() {
            continue;
        }
        let mut f = fixture();
        f.focus(1);
        // Give "repeat last" something to repeat.
        f.reader
            .handle(ReaderMsg::Timer, f.now + Duration::from_secs(1));
        let fx = f.run(cmd, 1);
        let quiet_ok = matches!(
            cmd,
            CoreCmd::SpeechStop
                | CoreCmd::SpeechPauseToggle
                | CoreCmd::SettingsReload
                | CoreCmd::SessionSafeModeOff
                | CoreCmd::BraillePanLeft
                | CoreCmd::BraillePanRight
                | CoreCmd::BraillePanLeftHalf
                | CoreCmd::BraillePanRightHalf
                | CoreCmd::BraillePanLeftCell
                | CoreCmd::BraillePanRightCell
                | CoreCmd::BrailleRefresh
        );
        // S-1 declares the chooser/prompt and history-list commands; S-2 gives them handlers.
        let s2_pending = matches!(
            cmd,
            CoreCmd::ChooserNext
                | CoreCmd::ChooserPrev
                | CoreCmd::ChooserPageDown
                | CoreCmd::ChooserPageUp
                | CoreCmd::ChooserFirst
                | CoreCmd::ChooserLast
                | CoreCmd::ChooserCategoryNext
                | CoreCmd::ChooserCategoryPrev
                | CoreCmd::ChooserActivate
                | CoreCmd::ChooserActivateSecondary
                | CoreCmd::ChooserBackspace
                | CoreCmd::ChooserDeleteWord
                | CoreCmd::ChooserClearFilter
                | CoreCmd::PromptHistoryPrev
                | CoreCmd::PromptHistoryNext
                | CoreCmd::PromptCursorLeft
                | CoreCmd::PromptCursorRight
                | CoreCmd::PromptCursorHome
                | CoreCmd::PromptCursorEnd
                | CoreCmd::PromptBackspace
                | CoreCmd::PromptDeleteChar
                | CoreCmd::PromptDeleteWord
                | CoreCmd::PromptClearLine
                | CoreCmd::InputCommandList
                | CoreCmd::SpeechHistoryList
                | CoreCmd::NotificationsList
                | CoreCmd::FindHistoryList
        );
        assert!(
            quiet_ok || s2_pending || !fx.is_empty(),
            "{} produced neither speech nor an effect",
            cmd.name()
        );
    }
}

#[test]
fn stop_and_pause_have_no_speech_but_pause_toggles_the_lane() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::SpeechPauseToggle, 1);
    assert_eq!(ctls(&fx), [SpeechCtl::Pause]);
    let fx = f.run(CoreCmd::SpeechPauseToggle, 1);
    assert_eq!(ctls(&fx), [SpeechCtl::Resume]);
    assert!(f.run(CoreCmd::SpeechStop, 1).is_empty());
}

#[test]
fn ring_changes_send_the_levels_before_the_confirmation_and_clamp() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::SpeechRingInc, 1);
    // SetParams first, then the words: "rate 55" is spoken at rate 55 (ADR-0005 6.2).
    assert!(matches!(
        fx.as_slice(),
        [
            ReaderEffect::SpeechCtl(SpeechCtl::SetParams(VoiceLevels {
                rate: 55,
                pitch: 50,
                volume: 100
            })),
            ReaderEffect::Speak(_)
        ]
    ));
    assert_eq!(spoken(&fx), ["rate 55"]);
    let fx = f.run(CoreCmd::SpeechRingDecLarge, 1);
    assert_eq!(spoken(&fx), ["rate 35"]);
    let fx = f.run(CoreCmd::SpeechRingNext, 1);
    assert_eq!(spoken(&fx), ["pitch 50"]);
    let fx = f.run(CoreCmd::SpeechRingInc, 1);
    assert_eq!(spoken(&fx), ["pitch 55"]);
    let fx = f.run(CoreCmd::SpeechVolumeUp, 1);
    assert_eq!(spoken(&fx), ["volume 100"], "clamped at the maximum");
    assert_eq!(f.reader.settings().speech.rate, 35);
    for _ in 0..30 {
        f.run(CoreCmd::SpeechRateDown, 1);
    }
    assert_eq!(f.reader.settings().speech.rate, 0);
}

#[test]
fn toggles_confirm_and_change_the_effective_settings_without_saving() {
    let mut f = fixture();
    assert_eq!(
        spoken(&f.run(CoreCmd::EchoTypedWordsToggle, 1)),
        ["speak typed words on"]
    );
    assert!(f.reader.settings().echo.typed_words);
    assert_eq!(
        spoken(&f.run(CoreCmd::EchoTypedCharsToggle, 1)),
        ["speak typed characters off"]
    );
    assert_eq!(
        spoken(&f.run(CoreCmd::EchoCommandKeysToggle, 1)),
        ["speak command keys on"]
    );
    assert_eq!(
        spoken(&f.run(CoreCmd::VerbosityCycle, 1)),
        ["verbosity verbose"]
    );
    assert_eq!(
        spoken(&f.run(CoreCmd::VerbosityCycle, 1)),
        ["verbosity brief"]
    );
    // Nothing is written anywhere: no Config effect from toggles (Q-1).
    assert!(
        f.run(CoreCmd::EchoTypedWordsToggle, 1)
            .iter()
            .all(|e| !matches!(e, ReaderEffect::Config(_)))
    );
}

#[test]
fn the_position_toggle_cycles_off_focus_always_and_the_count_toggle_flips() {
    use gorca_config::PositionReport;
    let mut f = fixture();
    assert_eq!(f.reader.settings().report.position, PositionReport::Focus);
    assert_eq!(
        spoken(&f.run(CoreCmd::ReportPositionCycle, 1)),
        ["item positions always"]
    );
    assert_eq!(f.reader.settings().report.position, PositionReport::Always);
    assert_eq!(
        spoken(&f.run(CoreCmd::ReportPositionCycle, 1)),
        ["item positions off"]
    );
    assert_eq!(f.reader.settings().report.position, PositionReport::Off);
    assert_eq!(
        spoken(&f.run(CoreCmd::ReportPositionCycle, 1)),
        ["item positions on focus"]
    );
    assert!(f.reader.settings().report.list_item_count);
    assert_eq!(
        spoken(&f.run(CoreCmd::ReportListItemCountToggle, 1)),
        ["list item counts off"]
    );
    assert!(!f.reader.settings().report.list_item_count);
}

#[test]
fn the_new_report_toggles_flip_settings_and_confirm() {
    let mut f = fixture();
    let cases: [(CoreCmd, &str, &str); 6] = [
        (
            CoreCmd::ReportChooserStatusToggle,
            "chooser status announcements off",
            "chooser status announcements on",
        ),
        (
            CoreCmd::ReportChooserTimeoutToggle,
            "chooser timeout announcements off",
            "chooser timeout announcements on",
        ),
        (
            CoreCmd::ReportFindWrapToggle,
            "find wrap announcements off",
            "find wrap announcements on",
        ),
        (
            CoreCmd::ReportFindCountToggle,
            "find match count announcements off",
            "find match count announcements on",
        ),
        (
            CoreCmd::ReportReviewFollowsToggle,
            "review follows announcements off",
            "review follows announcements on",
        ),
        (
            CoreCmd::ReportReviewMarksToggle,
            "review mark announcements off",
            "review mark announcements on",
        ),
    ];
    for (cmd, off, on) in cases {
        assert_eq!(spoken(&f.run(cmd, 1)), [off]);
        assert_eq!(spoken(&f.run(cmd, 1)), [on]);
    }
    let r = &f.reader.settings().report;
    assert!(
        r.chooser_status
            && r.chooser_timeout
            && r.find_wrap
            && r.find_count
            && r.review_follows
            && r.review_marks
    );
}

#[test]
fn the_experience_report_toggles_flip_settings_and_confirm() {
    let mut f = fixture();
    let cases: [(CoreCmd, &str, &str); 6] = [
        (
            CoreCmd::ReportSuggestionsAdaptiveToggle,
            "adaptive suggestions announcement off",
            "adaptive suggestions announcement on",
        ),
        (
            CoreCmd::ReportMapFallbackToggle,
            "map fallback announcement off",
            "map fallback announcement on",
        ),
        (
            CoreCmd::ReportMapPartialToggle,
            "partial map announcement off",
            "partial map announcement on",
        ),
        (
            CoreCmd::ReportExperienceResetToggle,
            "experience reset confirmation off",
            "experience reset confirmation on",
        ),
        (
            CoreCmd::ReportExperienceUnavailableToggle,
            "experience unavailable announcement off",
            "experience unavailable announcement on",
        ),
        (
            CoreCmd::ReportMapCellToggle,
            "map cell member announcement off",
            "map cell member announcement on",
        ),
    ];
    for (cmd, off, on) in cases {
        assert_eq!(spoken(&f.run(cmd, 1)), [off]);
        assert_eq!(spoken(&f.run(cmd, 1)), [on]);
    }
    let r = &f.reader.settings().report;
    assert!(
        r.suggestions_adaptive
            && r.map_fallback
            && r.map_partial
            && r.experience_reset
            && r.experience_unavailable
            && r.map_cell
    );
}

#[test]
fn brief_confirmations_say_only_the_value() {
    let mut f = fixture();
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[verbosity]\nconfirmations = \"brief\"\n",
        LoadCause::Startup,
    ))));
    assert_eq!(spoken(&f.run(CoreCmd::SpeechRingInc, 1)), ["55"]);
    assert_eq!(spoken(&f.run(CoreCmd::EchoTypedWordsToggle, 1)), ["on"]);
}

#[test]
fn typed_character_echo_follows_the_setting() {
    let mut f = fixture();
    let press = |epoch| {
        ReaderMsg::Key(KeyIntent {
            class: KeyClass::PassToApp,
            event: KeyEvent {
                unichar: 0x61,
                keysym: 0x61,
                ..intent(CoreCmd::SpeechStop, 1, 0).event
            },
            ..intent(CoreCmd::SpeechStop, 1, epoch)
        })
    };
    assert_eq!(spoken(&f.reader.handle(press(1), f.now)), ["a"]);
    f.run(CoreCmd::EchoTypedCharsToggle, 1);
    assert!(spoken(&f.reader.handle(press(9), f.now)).is_empty());
}

#[test]
fn speech_mode_cycle_speaks_before_muting_and_after_unmuting() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::SpeechModeCycle, 1);
    assert!(matches!(
        fx.as_slice(),
        [
            ReaderEffect::Speak(_),
            ReaderEffect::SpeechCtl(SpeechCtl::Mute(true))
        ]
    ));
    assert_eq!(spoken(&fx), ["speech off"]);
    let fx = f.run(CoreCmd::SpeechModeCycle, 1);
    assert!(matches!(
        fx.as_slice(),
        [
            ReaderEffect::SpeechCtl(SpeechCtl::Mute(false)),
            ReaderEffect::Speak(_)
        ]
    ));
    assert_eq!(spoken(&fx), ["speech on"]);
}

#[test]
fn repeat_last_speaks_the_last_focus_speech_again_with_the_key_epoch() {
    let mut f = fixture();
    assert_eq!(
        spoken(&f.run(CoreCmd::SpeechRepeatLast, 1)),
        ["nothing to repeat"]
    );
    f.focus(1);
    f.reader.handle(ReaderMsg::Timer, f.now);
    let before = f.epoch.current();
    let fx = f.run(CoreCmd::SpeechRepeatLast, 1);
    assert_eq!(spoken(&fx), ["OK button"]);
    let ReaderEffect::Speak(s) = &fx[0] else {
        panic!("speech expected")
    };
    assert!(s.utterance.epoch > before, "fresh epoch of the key press");
    // Repeating does not change what "last" is, and key echo / confirmations never replace it.
    f.run(CoreCmd::SpeechRingInc, 1);
    assert_eq!(spoken(&f.run(CoreCmd::SpeechRepeatLast, 1)), ["OK button"]);
}

#[test]
fn explain_last_says_a_summary_and_never_the_page_text() {
    let mut f = fixture();
    assert_eq!(
        spoken(&f.run(CoreCmd::DebugExplainLast, 1)),
        ["nothing to explain"]
    );
    f.focus(1);
    f.reader.handle(ReaderMsg::Timer, f.now);
    let said = spoken(&f.run(CoreCmd::DebugExplainLast, 1));
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].starts_with("explained: segments ") && said[0].ends_with("details in the log"),
        "{said:?}"
    );
    assert!(
        !said[0].contains("OK"),
        "the summary carries no page text: {said:?}"
    );
    // Explaining does not change what "last" is.
    assert_eq!(spoken(&f.run(CoreCmd::SpeechRepeatLast, 1)), ["OK button"]);
}

#[test]
fn explain_withholds_the_text_of_a_password_and_fails_closed_without_a_node() {
    let f = fixture();
    let plain = snap(3, Role::Button, "Save", None);
    assert!(!f.reader.explain_withholds_text(Some(&plain)));
    // The native role says password.
    let mut pw = (*snap(4, Role::TextEntry, "Pass", None)).clone();
    pw.set_test_role(Role::PasswordEntry);
    assert!(f.reader.explain_withholds_text(Some(&Arc::new(pw))));
    // Only the source record says password (an engine reporting it over a text-box token).
    let mut rec = (*snap(5, Role::TextEntry, "Pass", None)).clone();
    let mut r = (**rec.sem().rec.as_ref().unwrap()).clone();
    r.sem.role = gorca_model::sem::SemRole::PasswordBox;
    rec.sem_mut().rec = Some(Arc::new(r));
    assert!(f.reader.explain_withholds_text(Some(&Arc::new(rec))));
    // The node left the mirror, or the utterance was not about a node: secrecy is unknown.
    assert!(f.reader.explain_withholds_text(None));
}

#[test]
fn explain_last_is_a_dev_command_bound_in_every_preset() {
    let spec = CoreCmd::DebugExplainLast.spec();
    assert_eq!(spec.name, "debug.explain_last");
    assert_eq!(
        spec.available == Availability::Implemented,
        cfg!(debug_assertions),
        "implemented in dev builds only"
    );
    let presets = Presets::builtin();
    for preset in [gorca_config::Preset::Orca, gorca_config::Preset::Nvda] {
        for layout in [gorca_config::Layout::Desktop, gorca_config::Layout::Laptop] {
            let text = presets.get(preset, layout);
            let n = text.matches("= \"debug.explain_last\"").count();
            assert_eq!(n, 1, "{preset:?} {layout:?}");
        }
    }
}

#[test]
fn time_and_date() {
    let mut f = fixture();
    assert_eq!(spoken(&f.run(CoreCmd::InfoTimeDate, 1)), ["14:05"]);
    assert_eq!(
        spoken(&f.run(CoreCmd::InfoTimeDate, 2)),
        ["Tuesday, October 13, 2026"]
    );
}

#[test]
fn where_am_i_never_speaks_the_contents_of_a_password_field() {
    const SECRET: &str = "hunter2-correct-horse";
    // The native role says password; the fused role (from the record) is whatever the connector
    // made of it: no path may speak the contents.
    let mut f = fixture();
    let mut pw = (*snap(3, Role::PasswordEntry, "Password", Some(2))).clone();
    pw.set_value(Some(gorca_model::Value::Text(Arc::from(SECRET))));
    pw.set_description(Some(Arc::from("At least eight characters")));
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![
                snap(1, Role::Application, "Files", None),
                snap(2, Role::Window, "Login", Some(1)),
                Arc::new(pw),
            ],
            ..Default::default()
        },
        gorca_mirror::ApplyOrigin::Push,
    );
    f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(3) }),
        f.now,
    );
    f.reader.handle(ReaderMsg::Timer, f.now);
    for repeat in 1..=3 {
        let said = spoken(&f.run(CoreCmd::InfoWhereAmI, repeat)).join(" | ");
        assert!(!said.is_empty(), "repeat {repeat} says something");
        assert!(!said.contains(SECRET), "repeat {repeat}: {said}");
    }
    let info = spoken(&f.run(CoreCmd::DebugNodeInfo, 1)).join(" | ");
    assert!(!info.contains(SECRET), "{info}");
}

#[test]
fn x5_sensitive_app_focus_speech_is_sensitive_for_history_and_repeat() {
    const CANARY: &str = "x5-vault-canary";
    let mut f = fixture();
    let secret = Arc::new(
        (*snap(3, Role::Button, CANARY, Some(2)))
            .clone()
            .force_secret(),
    );
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![
                snap(1, Role::Application, "KeePassXC", None),
                snap(2, Role::Window, "Vault", Some(1)),
                secret,
            ],
            ..Default::default()
        },
        gorca_mirror::ApplyOrigin::Push,
    );
    let mut fx = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(3) }),
        f.now,
    );
    let id = fx
        .iter()
        .find_map(|e| {
            if let ReaderEffect::Speak(s) = e {
                Some(s.utterance.id)
            } else {
                None
            }
        })
        .expect("focus speech");
    assert_eq!(
        f.reader.text.sensitive_utt,
        Some(id),
        "the X-5 focus utterance is marked sensitive under the shared question"
    );
    f.reader.after_message(true, &mut fx);
    assert!(
        f.reader.cmd.quick.history.chooser_entries().is_empty(),
        "a sensitive utterance stays out of the chooser history list"
    );
    let mut review = ReaderEffects::new();
    let fx = f.run(CoreCmd::SpeechHistoryPrev, 1);
    review.extend(fx);
    let said = spoken(&review).join(" | ");
    assert!(
        !said.contains(CANARY),
        "history review leaked the canary: {said:?}"
    );
    let _ = review;
}

#[test]
fn where_am_i_uses_the_mirror_and_repeats_escalate() {
    let mut f = fixture();
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![
                snap(1, Role::Application, "Files", None),
                snap(2, Role::Window, "Downloads", Some(1)),
                snap(3, Role::Button, "Save", Some(2)),
            ],
            ..Default::default()
        },
        gorca_mirror::ApplyOrigin::Push,
    );
    f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(3) }),
        f.now,
    );
    f.reader.handle(ReaderMsg::Timer, f.now);
    let fx = f.run(CoreCmd::InfoWhereAmI, 1);
    assert_eq!(spoken(&fx), ["Files, Downloads window, Save button"]);
    assert!(
        fx.iter().any(|e| matches!(
            e,
            ReaderEffect::Demand {
                why: gorca_mirror::fill::DemandWhy::WhereAmI,
                outcome: gorca_mirror::fill::DemandOutcome::Hit,
                ..
            }
        )),
        "{fx:?}"
    );
    assert_eq!(spoken(&f.run(CoreCmd::InfoWhereAmI, 3)), ["S a v e"]);
    // The title is re-read from the window, not served from the mirror (a page changes its
    // title without the frame announcing it); the reply answers.
    assert_eq!(window_title_answer(&mut f, 1, "Downloads"), ["Downloads"]);
    assert_eq!(
        window_title_answer(&mut f, 2, "Downloads"),
        ["D o w n l o a d s"]
    );
    let info = spoken(&f.run(CoreCmd::DebugNodeInfo, 1));
    assert!(
        info[0].contains("node 3") && info[0].contains("2 ancestors"),
        "{info:?}"
    );
}

#[test]
fn where_am_i_on_a_miss_fetches_once_and_answers_on_the_reply() {
    let mut f = fixture();
    // Focus a node the mirror does not know yet; the focus fetch is for an older epoch.
    f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(5) }),
        f.now,
    );
    f.reader.handle(ReaderMsg::Timer, f.now);
    let fx = f.run(CoreCmd::InfoWhereAmI, 1);
    let epoch = f.epoch.current();
    assert!(
        matches!(
            fx.as_slice(),
            [
                ReaderEffect::Demand {
                    why: gorca_mirror::fill::DemandWhy::WhereAmI,
                    outcome: gorca_mirror::fill::DemandOutcome::Miss,
                    ..
                },
                ReaderEffect::Fetch {
                    class: gorca_rt::BudgetClass::Interactive,
                    ..
                }
            ]
        ),
        "{fx:?}"
    );
    let reply = QueryReply {
        node: key(5),
        epoch,
        kind: crate::reader::FetchKind::Focus,
        result: Ok(snap(5, Role::Link, "Docs", None)),
    };
    let fx = f.reader.handle(ReaderMsg::Reply(reply), f.now);
    assert_eq!(spoken(&fx), ["Docs link"]);
}

#[test]
fn a_late_reply_after_a_newer_key_is_dropped_and_a_timeout_speaks_the_partial_answer() {
    let mut f = fixture();
    f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(5) }),
        f.now,
    );
    f.reader.handle(ReaderMsg::Timer, f.now);
    f.run(CoreCmd::InfoWhereAmI, 1);
    let asked = f.epoch.current();
    // The user presses another key before the answer arrives: the answer is stale (E-3).
    f.epoch.advance();
    let reply = QueryReply {
        node: key(5),
        epoch: asked,
        kind: crate::reader::FetchKind::Info,
        result: Ok(snap(5, Role::Link, "Docs", None)),
    };
    assert!(spoken(&f.reader.handle(ReaderMsg::Reply(reply), f.now)).is_empty());
    assert_eq!(f.reader.stale_replies_dropped(), 1);

    // A timed-out fetch says so instead of staying silent.
    f.run(CoreCmd::InfoWhereAmI, 1);
    let reply = QueryReply {
        node: key(5),
        epoch: f.epoch.current(),
        kind: crate::reader::FetchKind::Info,
        result: Err(gorca_connector_api::BackendError::Timeout),
    };
    let fx = f.reader.handle(ReaderMsg::Reply(reply), f.now);
    assert_eq!(spoken(&fx), ["application not responding"]);
}

#[test]
fn without_focus_the_node_commands_say_so() {
    let mut f = fixture();
    assert_eq!(spoken(&f.run(CoreCmd::InfoWhereAmI, 1)), ["no focus"]);
}

#[test]
fn learn_mode_toggles_the_grab_set_and_describes_keys() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::InputLearnModeToggle, 1);
    assert_eq!(spoken(&fx), ["learn mode on, Escape to exit"]);
    assert!(matches!(
        fx.first(),
        Some(ReaderEffect::SetGrabSet(g)) if g.grab_all && g.ctx.mode == gorca_input_api::ModeKind::InputHelp
    ));
    assert_eq!(
        f.reader.mode(),
        Mode::InputHelp {
            resume: BaseMode::Focus
        }
    );
    // A described key is spoken, not executed.
    let mut i = intent(CoreCmd::InfoWindowTitle, 1, f.epoch.current().0 + 1);
    i.class = KeyClass::Described(Some(CoreCmd::InfoWindowTitle.id()));
    i.chord = Some(gorca_input_api::ChordKey {
        mods: Modifiers::GORCA,
        key: gorca_input_api::KeyRef::Code(28),
    });
    let fx = f.reader.handle(ReaderMsg::Key(i), f.now);
    assert_eq!(
        spoken(&fx),
        ["gorca T: report the window title; twice to spell it"]
    );
    i.class = KeyClass::Described(Some(CoreCmd::ReviewSayAll.id()));
    let fx = f.reader.handle(ReaderMsg::Key(i), f.now);
    assert_eq!(spoken(&fx), ["gorca T: read from the review cursor"]);
    i.class = KeyClass::Described(None);
    assert_eq!(
        spoken(&f.reader.handle(ReaderMsg::Key(i), f.now)),
        ["gorca T: not bound"]
    );
    // ADR-0034 2.1: pressing the learn command again inside learn mode opens the command list,
    // ending learn mode and keeping its resume.
    let fx = f.run(CoreCmd::InputLearnModeToggle, 1);
    assert!(matches!(
        f.reader.mode(),
        Mode::Chooser {
            resume: BaseMode::Focus,
            ..
        }
    ));
    assert!(
        spoken(&fx).concat().contains("stop speech"),
        "{:?}",
        spoken(&fx)
    );
    let fx = f
        .reader
        .handle(ReaderMsg::Mode(crate::ModeMsg::ChooserClose), f.now);
    assert!(spoken(&fx).is_empty());
    assert_eq!(f.reader.mode(), Mode::Focus);
    // Leaving works from a lane alert (LM-3).
    f.run(CoreCmd::InputLearnModeToggle, 1);
    f.control(ControlMsg::Mode(crate::ModeMsg::InputHelpExit));
    assert_eq!(f.reader.mode(), Mode::Focus);
}

#[test]
fn pass_next_key_empties_the_grab_set_and_ends_on_the_next_key_or_the_timeout() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::InputPassNextKey, 1);
    assert_eq!(spoken(&fx), ["pass next key"]);
    assert!(matches!(
        fx.first(),
        Some(ReaderEffect::SetGrabSet(g)) if g.is_empty()
    ));
    assert!(fx.iter().any(|e| matches!(e, ReaderEffect::ArmTimer(_))));
    // Modifier keys do not end it; the first other key does and restores the grabs.
    let key_msg = |keysym: u32| {
        ReaderMsg::Key(KeyIntent {
            class: KeyClass::PassToApp,
            event: KeyEvent {
                keysym,
                unichar: 0,
                ..intent(CoreCmd::SpeechStop, 1, 0).event
            },
            ..intent(CoreCmd::SpeechStop, 1, 1)
        })
    };
    f.reader.handle(key_msg(0xffe1), f.now);
    assert!(matches!(f.reader.mode(), Mode::PassThrough { .. }));
    let fx = f.reader.handle(key_msg(0xffbf), f.now);
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert!(fx.iter().any(
        |e| matches!(e, ReaderEffect::SetGrabSet(g) if !g.is_empty() || g.modifiers.is_empty())
    ));

    // Timeout: nobody typed anything for 10 s.
    f.run(CoreCmd::InputPassNextKey, 1);
    let fx = f.reader.handle(
        ReaderMsg::Timer,
        f.now + crate::PASS_TIMEOUT + Duration::from_millis(1),
    );
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert_eq!(spoken(&fx), ["pass next key cancelled"]);
}

#[test]
fn settings_reload_save_and_their_results() {
    let mut f = fixture();
    assert!(matches!(
        f.run(CoreCmd::SettingsReload, 1).as_slice(),
        [ReaderEffect::Config(ConfigRequest::Reload)]
    ));
    f.run(CoreCmd::SpeechRateUp, 1);
    let fx = f.run(CoreCmd::SettingsSave, 1);
    let [ReaderEffect::Config(ConfigRequest::Save(o))] = fx.as_slice() else {
        panic!("{fx:?}")
    };
    assert_eq!(o.rate, Some(55));
    for (r, text) in [
        (SaveResult::Saved, "settings saved"),
        (
            SaveResult::FileChanged,
            "not saved: settings file changed on disk",
        ),
        (
            SaveResult::NewerSchema,
            "not saved: settings file is from a newer version",
        ),
        (SaveResult::Failed, "settings could not be saved"),
        (
            SaveResult::OutcomeUnknown,
            "save outcome unknown: the settings file may have been saved",
        ),
    ] {
        let fx = f.control(ControlMsg::Settings(SettingsMsg::SaveResult(r)));
        assert_eq!(spoken(&fx), [text]);
    }
}

#[test]
fn a_file_reload_keeps_unrelated_runtime_changes_and_an_explicit_one_reverts() {
    let mut f = fixture();
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    f.run(CoreCmd::SpeechRateUp, 1);
    f.run(CoreCmd::EchoTypedWordsToggle, 1);
    // The user edits the file: the rate changes there, the toggle is untouched (HR-4).
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[speech]\nrate = 30\n",
        LoadCause::FileChanged,
    ))));
    assert_eq!(spoken(&fx), ["settings reloaded"]);
    assert_eq!(f.reader.settings().speech.rate, 30, "the file edit wins");
    assert!(f.reader.settings().echo.typed_words, "the toggle survives");
    assert!(ctls(&fx).contains(&SpeechCtl::SetParams(VoiceLevels {
        rate: 30,
        pitch: 50,
        volume: 100
    })));
    // Explicit reload: revert to the saved file.
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[speech]\nrate = 30\n",
        LoadCause::Explicit,
    ))));
    assert_eq!(spoken(&fx), ["settings reloaded"]);
    assert!(!f.reader.settings().echo.typed_words);
    // Our own save: the overlay becomes part of the file.
    f.run(CoreCmd::SpeechRateUp, 1);
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[speech]\nrate = 35\n",
        LoadCause::Saved,
    ))));
    assert_eq!(f.reader.settings().speech.rate, 35);
}

#[test]
fn a_content_edit_reload_is_silent_and_an_external_change_still_announces() {
    let mut f = fixture();
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[speech]\nrate = 40\n",
        LoadCause::Startup,
    ))));
    // Our own Control1 content publish (keymap/dictionary/symbol edit): CTL-4 silence.
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[speech]\nrate = 30\n",
        LoadCause::ContentEdit,
    ))));
    assert!(
        spoken(&fx).is_empty(),
        "a self-write content edit must not speak: {fx:?}"
    );
    assert_eq!(f.reader.settings().speech.rate, 30);
    // A real external file edit still announces the reload.
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[speech]\nrate = 35\n",
        LoadCause::FileChanged,
    ))));
    assert_eq!(spoken(&fx), ["settings reloaded"]);
    assert_eq!(f.reader.settings().speech.rate, 35);
}

#[test]
fn the_synthetic_structure_toggle_reaches_the_plugin_service_live() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

    use crate::plugin_port::{Governor, PluginService, ScopeRunner, ScopeSpec};

    #[derive(Debug)]
    struct TogglePlugins {
        enabled: AtomicBool,
        calls: Mutex<Vec<bool>>,
    }

    impl TogglePlugins {
        fn new() -> Self {
            Self {
                enabled: AtomicBool::new(false),
                calls: Mutex::new(Vec::new()),
            }
        }
        fn calls(&self) -> Vec<bool> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }
    }

    impl PluginService for TogglePlugins {
        fn wants_url(&self) -> bool {
            false
        }
        fn open(
            &self,
            _scope: &ScopeSpec,
            _wake: Arc<dyn Fn() + Send + Sync>,
        ) -> Option<Box<dyn ScopeRunner>> {
            None
        }
        fn governor(&self) -> Arc<Governor> {
            Arc::new(Governor::default())
        }
        fn scope_holds(&self, _open: &ScopeSpec, _url: &str) -> bool {
            true
        }
        fn structure_enabled(&self) -> bool {
            self.enabled.load(AtomicOrdering::Relaxed)
        }
        fn set_structure_enabled(&self, on: bool) {
            self.enabled.store(on, AtomicOrdering::Relaxed);
            if let Ok(mut calls) = self.calls.lock() {
                calls.push(on);
            }
        }
    }

    let plugins = Arc::new(TogglePlugins::new());
    let mut f = fixture();
    f.reader.plugins = Some(plugins.clone());
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    assert!(
        f.reader.settings().report.synthetic_structure,
        "synthetic structure is on by default"
    );
    // Off: the setting changes and the live service is told at once (SF-8).
    let fx = f.run(CoreCmd::ReportSyntheticStructureToggle, 1);
    assert!(!f.reader.settings().report.synthetic_structure);
    assert!(!plugins.structure_enabled());
    assert_eq!(plugins.calls(), [false]);
    assert!(
        !spoken(&fx).is_empty(),
        "the toggle announces the new state"
    );
    // On: same live path.
    let _ = f.run(CoreCmd::ReportSyntheticStructureToggle, 1);
    assert!(f.reader.settings().report.synthetic_structure);
    assert!(plugins.structure_enabled());
    assert_eq!(plugins.calls(), [false, true]);
    // A settings reload that changes the stored value also follows the live switch.
    let _ = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[report]\nsynthetic_structure = false\n",
        LoadCause::FileChanged,
    ))));
    assert!(!f.reader.settings().report.synthetic_structure);
    assert!(!plugins.structure_enabled());
    assert_eq!(plugins.calls(), [false, true, false]);
    // A reload with the same value does not re-apply.
    let _ = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[report]\nsynthetic_structure = false\n",
        LoadCause::FileChanged,
    ))));
    assert_eq!(plugins.calls(), [false, true, false]);
}

#[test]
fn startup_publishes_the_grab_set_and_speaks_problems_once_per_distinct_set() {
    let mut f = fixture();
    let bad = "[speech]\nrate = \"x\"\nbogus = 1\n";
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        bad,
        LoadCause::Startup,
    ))));
    assert!(
        fx.iter()
            .any(|e| matches!(e, ReaderEffect::SetGrabSet(g) if !g.modifiers.is_empty()))
    );
    assert_eq!(spoken(&fx), ["Settings: 2 problems"]);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        bad,
        LoadCause::FileChanged,
    ))));
    assert_eq!(
        spoken(&fx),
        ["settings reloaded"],
        "the same set is not announced again"
    );
    let fx = f.run(CoreCmd::SettingsReportProblems, 1);
    let t = &spoken(&fx)[0];
    assert!(
        t.starts_with("2 settings problems. ") && t.contains("speech.rate"),
        "{t}"
    );
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::FileChanged,
    ))));
    assert_eq!(spoken(&fx), ["settings reloaded"]);
    assert_eq!(
        spoken(&f.run(CoreCmd::SettingsReportProblems, 1)),
        ["no settings problems"]
    );
}

#[test]
fn caps_lock_drop_is_announced_once() {
    let mut f = fixture();
    let mut l = (*loaded("", LoadCause::Startup)).clone();
    l.caps_lock_dropped = true;
    let l = Arc::new(l);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::clone(&l))));
    assert!(
        spoken(&fx)
            .iter()
            .any(|t| t.contains("gorca key is Insert"))
    );
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(l)));
    assert!(
        !spoken(&fx)
            .iter()
            .any(|t| t.contains("gorca key is Insert"))
    );
}

#[test]
fn input_notices_are_announced_once() {
    let mut f = fixture();
    let n = |f: &mut Fx, n| spoken(&f.control(ControlMsg::Input(n)));
    assert_eq!(n(&mut f, InputNotice::HeldByOtherScreenReader).len(), 1);
    assert!(n(&mut f, InputNotice::HeldByOtherScreenReader).is_empty());
    assert_eq!(
        n(&mut f, InputNotice::Lost),
        ["keyboard commands unavailable"]
    );
    assert!(
        n(&mut f, InputNotice::Lost).is_empty(),
        "retries stay quiet"
    );
    assert_eq!(
        n(&mut f, InputNotice::Restored),
        ["keyboard commands restored"]
    );
    assert!(n(&mut f, InputNotice::Restored).is_empty());
    assert_eq!(
        n(&mut f, InputNotice::Lost).len(),
        1,
        "a new loss is news again"
    );
}

#[test]
fn a_stuck_modifier_is_named_with_the_one_tap_hint() {
    let mut f = fixture();
    let said = spoken(&f.control(ControlMsg::Input(InputNotice::ModifierStuck(0xff63))));
    assert_eq!(said, ["Insert stuck, tap Insert"]);
    let said = spoken(&f.control(ControlMsg::Input(InputNotice::ModifierStuck(0xff9e))));
    assert_eq!(said, ["Keypad Insert stuck, tap Keypad Insert"]);
}

#[test]
fn the_modifier_double_tap_is_described_in_learn_mode_only() {
    let mut f = fixture();
    let mut i = intent(CoreCmd::SpeechStop, 1, 1);
    i.class = KeyClass::ModifierPassThrough;
    assert!(spoken(&f.reader.handle(ReaderMsg::Key(i), f.now)).is_empty());
    f.run(CoreCmd::InputLearnModeToggle, 1);
    i.epoch = f.epoch.current();
    assert_eq!(
        spoken(&f.reader.handle(ReaderMsg::Key(i), f.now)),
        ["gorca key passed to application"]
    );
}

#[test]
fn announcements_survive_focus_changes_and_command_answers_do_not() {
    let mut f = fixture();
    let fx = f.control(ControlMsg::Input(InputNotice::HeldByOtherScreenReader));
    let ReaderEffect::Speak(s) = &fx[0] else {
        panic!("speech expected")
    };
    assert!(s.utterance.survives_focus_change);
    let fx = f.run(CoreCmd::InfoTimeDate, 1);
    let ReaderEffect::Speak(s) = &fx[0] else {
        panic!("speech expected")
    };
    assert!(!s.utterance.survives_focus_change);
    assert_eq!(s.utterance.prio, gorca_model::Prio::Interrupt);
}

#[test]
fn the_reader_acknowledges_keys_to_the_lane() {
    let mut f = fixture();
    let links = gorca_input_api::LaneLinks::new();
    f.reader = fixture().reader.with_links(Arc::clone(&links));
    f.run(CoreCmd::InfoTimeDate, 1);
    f.run(CoreCmd::InfoTimeDate, 1);
    assert_eq!(
        links.reader_ack.load(std::sync::atomic::Ordering::Acquire),
        2
    );
}

#[test]
fn an_ambiguous_chord_is_never_run_but_the_user_is_told_to_press_again() {
    let mut f = fixture();
    let mut i = intent(CoreCmd::SettingsSave, 1, 1);
    // The chord matches settings.save but Mutter's fate for the key is unknown.
    i.class = KeyClass::Ambiguous {
        committed: Some(CoreCmd::SettingsSave.id()),
    };
    let fx = f.reader.handle(ReaderMsg::Key(i), f.now);
    assert_eq!(spoken(&fx), ["again"]);
    assert!(
        fx.iter().all(|e| !matches!(e, ReaderEffect::Config(_))),
        "the command did not run"
    );
    assert_eq!(
        (f.reader.ambiguous_keys(), f.reader.ambiguous_cues()),
        (1, 1)
    );
    // No command behind it (a modifier, an unbound key) or a release: silent, still counted.
    i.class = KeyClass::Ambiguous { committed: None };
    assert!(f.reader.handle(ReaderMsg::Key(i), f.now).is_empty());
    i.class = KeyClass::Ambiguous {
        committed: Some(CoreCmd::SettingsSave.id()),
    };
    i.kind = PressKind::Release;
    assert!(f.reader.handle(ReaderMsg::Key(i), f.now).is_empty());
    assert_eq!(
        (f.reader.ambiguous_keys(), f.reader.ambiguous_cues()),
        (3, 1)
    );
}

#[test]
fn unknown_command_ids_are_ignored() {
    let mut f = fixture();
    let mut i = intent(CoreCmd::SpeechStop, 1, 1);
    i.class = KeyClass::Command(CmdId(u32::MAX));
    assert!(f.reader.handle(ReaderMsg::Key(i), f.now).is_empty());
}

#[test]
fn overlay_type_is_re_exported_for_saving() {
    assert!(Overlay::default().is_empty());
}

// ---- extension hook points (M5) ----

#[derive(Debug, Default)]
struct RecordingExt {
    commands: std::sync::Mutex<Vec<(String, u32)>>,
}

impl crate::AppExt for RecordingExt {
    fn on_event(&self, _ev: &gorca_model::NodeEvent) -> crate::ExtVerdict {
        crate::ExtVerdict::Pass
    }
    fn present(
        &self,
        snap: &crate::ExtNode,
        _ctx: crate::PresentContext,
        _epoch: u64,
    ) -> Option<Vec<gorca_model::Segment>> {
        (snap.name.as_deref() == Some("OK")).then(|| {
            vec![gorca_model::Segment::new(
                Arc::from("ext says"),
                gorca_model::SegmentKind::Text,
            )]
        })
    }
    fn command(&self, ext: &str, local: u32) {
        self.commands.lock().unwrap().push((ext.to_owned(), local));
    }
}

#[derive(Debug, Default)]
struct RecordingSource(Arc<RecordingExt>);

impl crate::ExtSource for RecordingSource {
    fn attach(&self, _app: AppId, _info: &gorca_model::AppInfo) -> Option<Arc<dyn crate::AppExt>> {
        Some(self.0.clone())
    }
    fn detach(&self, _app: AppId) {}
    fn for_app(&self, _app: AppId) -> Option<Arc<dyn crate::AppExt>> {
        Some(self.0.clone())
    }
    fn set_sink(&self, _sink: Arc<dyn crate::ExtSink>) {}
}

#[test]
fn an_extension_presentation_replaces_the_core_one() {
    let mut f = fixture();
    f.reader = f.reader.with_ext(Arc::new(RecordingSource::default()));
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![
                snap(1, Role::Button, "OK", Some(2)),
                snap(3, Role::Button, "Cancel", Some(2)),
            ],
            ..Default::default()
        },
        gorca_mirror::ApplyOrigin::Push,
    );
    let fx = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(1) }),
        f.now,
    );
    assert_eq!(spoken(&fx), ["ext says"]);
    // A node the extension declines is presented by the core.
    let later = f.now + Duration::from_millis(500);
    let fx = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(3) }),
        later,
    );
    let fx2 = f
        .reader
        .handle(ReaderMsg::Timer, later + Duration::from_millis(200));
    let all: Vec<String> = spoken(&fx).into_iter().chain(spoken(&fx2)).collect();
    assert_eq!(all, ["Cancel button"]);
}

#[test]
fn extension_speech_interrupts_for_answers_and_survives_focus_for_notices() {
    let mut f = fixture();
    let fx = f.reader.handle(
        ReaderMsg::Background(crate::BackgroundMsg::ExtSay {
            ir: Box::new(crate::ext::ext_words_ir(
                [(gorca_model::SegmentKind::Said, "answer")],
                crate::ext::VIA_EXT_SAY,
            )),
            interrupt: true,
        }),
        f.now,
    );
    assert_eq!(spoken(&fx), ["answer"]);
    let fx = f.reader.handle(
        ReaderMsg::Background(crate::BackgroundMsg::ExtSay {
            ir: Box::new(crate::ext::ext_words_ir(
                [(gorca_model::SegmentKind::Said, "notice")],
                crate::ext::VIA_EXT_SAY,
            )),
            interrupt: false,
        }),
        f.now,
    );
    let ReaderEffect::Speak(s) = &fx[0] else {
        panic!("expected speech");
    };
    assert!(s.utterance.survives_focus_change);
}

#[test]
fn an_extension_command_is_queued_to_the_host_never_run_in_the_reader() {
    use crate::{ExtCmdSpec, ExtCommands};
    // The process-wide registry is installed once; this test owns the `ext.core_test.*` names.
    let mut reg = ExtCommands::new();
    let id = reg
        .register(ExtCmdSpec {
            name: "ext.core_test.run".to_owned(),
            ext: "core-test".to_owned(),
            local: 42,
            help: "run the core test command".to_owned(),
            contexts: ContextMask::ANY,
            max_press: 1,
            interrupts: true,
        })
        .unwrap();
    let _ = reg.install();
    let id = ExtCommands::installed()
        .and_then(|r| r.by_name("ext.core_test.run"))
        .map_or(id, |(i, _)| i);

    let src = Arc::new(RecordingSource::default());
    let mut f = fixture();
    f.reader = f.reader.with_ext(src.clone());
    f.focus(1);
    let mut it = intent(CoreCmd::SpeechStop, 1, f.epoch.current().0);
    it.class = KeyClass::Command(id);
    let fx = f.reader.handle(ReaderMsg::Key(it), f.now);
    assert!(
        spoken(&fx).is_empty(),
        "the answer comes later, from the host"
    );
    assert_eq!(
        *src.0.commands.lock().unwrap(),
        vec![("core-test".to_owned(), 42)]
    );
}

#[test]
fn the_punctuation_cycle_is_confirmed_in_the_speech_language() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::SpeechPunctuationCycle, 1);
    assert_eq!(spoken(&fx), ["punctuation most"]);
    f.reader.cmd.file.speech.language = "ru".to_owned();
    f.reader.cmd.republish();
    let fx = f.run(CoreCmd::SpeechPunctuationCycle, 1);
    assert_eq!(spoken(&fx), ["пунктуация: вся"]);
    let fx = f.run(CoreCmd::SpeechPunctuationCycle, 1);
    assert_eq!(spoken(&fx), ["пунктуация: нет"]);
    let fx = f.run(CoreCmd::SpeechPunctuationCycle, 1);
    assert_eq!(spoken(&fx), ["пунктуация: некоторая"]);
}

/// Run `info.window_title`, expect one Interactive fetch of the window (node 2), answer it with
/// the window named `title` and return what was spoken.
fn window_title_answer(f: &mut Fx, repeat: u8, title: &str) -> Vec<String> {
    let fx = f.run(CoreCmd::InfoWindowTitle, repeat);
    assert!(
        matches!(
            fx.as_slice(),
            [ReaderEffect::Fetch {
                node,
                class: gorca_rt::BudgetClass::Interactive,
                ..
            }] if *node == key(2)
        ),
        "{fx:?}"
    );
    let reply = QueryReply {
        node: key(2),
        epoch: f.epoch.current(),
        kind: crate::reader::FetchKind::Info,
        result: Ok(snap(2, Role::Window, title, Some(1))),
    };
    spoken(&f.reader.handle(ReaderMsg::Reply(reply), f.now))
}

#[test]
fn window_title_is_fresh_after_a_page_changes_it_and_falls_back_to_the_cache() {
    let mut f = fixture();
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![
                snap(1, Role::Application, "Browser", None),
                snap(2, Role::Window, "Inbox", Some(1)),
                snap(3, Role::Button, "Save", Some(2)),
            ],
            ..Default::default()
        },
        gorca_mirror::ApplyOrigin::Push,
    );
    f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(3) }),
        f.now,
    );
    f.reader.handle(ReaderMsg::Timer, f.now);
    // The mirror still holds the old name, the window now has a new one.
    assert_eq!(
        window_title_answer(&mut f, 1, "Chat with Anna"),
        ["Chat with Anna"]
    );
    // A timed-out read answers from the cache instead of staying silent.
    f.run(CoreCmd::InfoWindowTitle, 1);
    let reply = QueryReply {
        node: key(2),
        epoch: f.epoch.current(),
        kind: crate::reader::FetchKind::Info,
        result: Err(gorca_connector_api::BackendError::Timeout),
    };
    assert_eq!(
        spoken(&f.reader.handle(ReaderMsg::Reply(reply), f.now)),
        ["Inbox"]
    );
}

/// A page deep in the tree: the mirror holds the focused node but not its upper ancestors. The
/// window title is found by following the parents, not answered "unavailable".
#[test]
fn window_title_climbs_to_the_window_when_the_mirror_lacks_the_ancestry() {
    let mut f = fixture();
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![
                snap(9, Role::Link, "Inbox link", Some(8)),
                snap(8, Role::Panel, "", Some(7)),
            ],
            ..Default::default()
        },
        gorca_mirror::ApplyOrigin::Push,
    );
    f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(9) }),
        f.now,
    );
    f.reader.handle(ReaderMsg::Timer, f.now);
    let mut next = 7;
    let fx = f.run(CoreCmd::InfoWindowTitle, 1);
    assert!(
        matches!(fx.as_slice(), [ReaderEffect::Fetch { node, .. }] if *node == key(next)),
        "{fx:?}"
    );
    for up in [6, 5] {
        let reply = QueryReply {
            node: key(next),
            epoch: f.epoch.current(),
            kind: crate::reader::FetchKind::Info,
            result: Ok(snap(next, Role::Panel, "", Some(up))),
        };
        let fx = f.reader.handle(ReaderMsg::Reply(reply), f.now);
        next = up;
        assert!(
            matches!(fx.as_slice(), [ReaderEffect::Fetch { node, .. }] if *node == key(next)),
            "{fx:?}"
        );
    }
    let reply = QueryReply {
        node: key(next),
        epoch: f.epoch.current(),
        kind: crate::reader::FetchKind::Info,
        result: Ok(snap(next, Role::Window, "Chat with Anna", Some(1))),
    };
    let fx = f.reader.handle(ReaderMsg::Reply(reply), f.now);
    assert_eq!(spoken(&fx), ["Chat with Anna"]);
}

#[test]
fn report_toggles_cycle_and_announce() {
    let mut f = fixture();
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    let fx = f.run(CoreCmd::ReportDiagnosticsToggle, 1);
    assert_eq!(spoken(&fx), ["diagnostics announcements off"]);
    assert!(!f.reader.settings().report.diagnostics);
    let fx = f.run(CoreCmd::ReportDiagnosticsToggle, 1);
    assert_eq!(spoken(&fx), ["diagnostics announcements on"]);
    assert!(f.reader.settings().report.diagnostics);
    let fx = f.run(CoreCmd::ReportSafeModeToggle, 1);
    assert_eq!(spoken(&fx), ["safe mode announcements off"]);
    let fx = f.run(CoreCmd::ReportRestartToggle, 1);
    assert_eq!(spoken(&fx), ["report every restart"]);
    let fx = f.run(CoreCmd::ReportRestartToggle, 1);
    assert_eq!(spoken(&fx), ["restart announcements off"]);
    let fx = f.run(CoreCmd::ReportRestartToggle, 1);
    assert_eq!(spoken(&fx), ["report restart once"]);
}

#[test]
fn diagnostics_command_asks_the_daemon_and_announces_by_setting() {
    let mut f = fixture();
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    let fx = f.run(CoreCmd::SessionSaveDiagnostics, 1);
    assert!(
        fx.iter()
            .any(|e| matches!(e, ReaderEffect::Daemon(DaemonRequest::SaveDiagnostics))),
        "{fx:?}"
    );
    let fx = f.control(ControlMsg::Diagnostics(DiagNotice::Saved(Arc::from(
        "/state/diag/a.tar.zst",
    ))));
    assert_eq!(spoken(&fx), ["diagnostics saved to /state/diag/a.tar.zst"]);
    f.run(CoreCmd::ReportDiagnosticsToggle, 1);
    let fx = f.control(ControlMsg::Diagnostics(DiagNotice::Saved(Arc::from(
        "/state/diag/b.tar.zst",
    ))));
    assert!(spoken(&fx).is_empty());
    let fx = f.control(ControlMsg::Diagnostics(DiagNotice::Failed));
    assert_eq!(spoken(&fx), ["diagnostics could not be saved"]);
}

#[test]
fn a_reader_restart_is_announced() {
    let mut f = fixture();
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    let fx = f.control(ControlMsg::ReaderRestart);
    assert_eq!(spoken(&fx), ["gorca restarted"]);
}

#[test]
fn safe_mode_off_is_a_noop_outside_safe_mode() {
    let mut f = fixture();
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    let fx = f.run(CoreCmd::SessionSafeModeOff, 1);
    assert!(spoken(&fx).is_empty(), "{:?}", spoken(&fx));
    assert!(
        !fx.iter()
            .any(|e| matches!(e, ReaderEffect::Daemon(DaemonRequest::LeaveSafeMode))),
        "{fx:?}"
    );
}

#[test]
fn safe_mode_off_announces_when_enabled_and_asks_the_daemon() {
    let mut f = fixture_with_notices(vec![StartupNotice::SafeMode]);
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    let fx = f.run(CoreCmd::SessionSafeModeOff, 1);
    assert_eq!(spoken(&fx), ["leaving safe mode, restarting"]);
    assert!(
        fx.iter()
            .any(|e| matches!(e, ReaderEffect::Daemon(DaemonRequest::LeaveSafeMode))),
        "{fx:?}"
    );
    f.run(CoreCmd::ReportSafeModeToggle, 1);
    let fx = f.run(CoreCmd::SessionSafeModeOff, 1);
    assert!(spoken(&fx).is_empty());
    assert!(
        fx.iter()
            .any(|e| matches!(e, ReaderEffect::Daemon(DaemonRequest::LeaveSafeMode))),
        "{fx:?}"
    );
}

fn fixture_with_notices(notices: Vec<StartupNotice>) -> Fx {
    let Fx {
        reader,
        writer,
        epoch,
        now,
    } = fixture();
    Fx {
        reader: reader.with_startup_notices(notices),
        writer,
        epoch,
        now,
    }
}

#[test]
fn startup_restart_notice_respects_report_restart() {
    let mut f = fixture_with_notices(vec![StartupNotice::Restart {
        unclean: true,
        report_written: true,
    }]);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    assert_eq!(
        spoken(&fx),
        ["gorca restarted after an error; crash report saved"]
    );

    let mut f = fixture_with_notices(vec![StartupNotice::Restart {
        unclean: false,
        report_written: false,
    }]);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    assert!(spoken(&fx).is_empty(), "clean restart silent on `once`");

    let mut f = fixture_with_notices(vec![StartupNotice::Restart {
        unclean: false,
        report_written: false,
    }]);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[report]\nrestart = \"always\"\n",
        LoadCause::Startup,
    ))));
    assert_eq!(spoken(&fx), ["gorca restarted"]);

    let mut f = fixture_with_notices(vec![StartupNotice::Restart {
        unclean: true,
        report_written: false,
    }]);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[report]\nrestart = \"off\"\n",
        LoadCause::Startup,
    ))));
    assert!(spoken(&fx).is_empty());
}

/// G-16 (ADR-0031 §2.3.2): each `report.addon_*` field silences its notice; the unusable trust
/// file notice is security text and always speaks.
#[test]
fn addon_notices_respect_their_report_fields() {
    let name: std::sync::Arc<str> = "Helpdesk".into();
    for (key, notice, text) in [
        (
            "addon_found",
            PluginNotice::AddonFound { name: name.clone() },
            "New add-on Helpdesk found, not trusted. Use gorca plugin trust to enable it.",
        ),
        (
            "addon_changed",
            PluginNotice::AddonChanged { name: name.clone() },
            "Add-on Helpdesk changed since you trusted it and was stopped.",
        ),
        (
            "addon_incompatible",
            PluginNotice::AddonIncompatible { name: name.clone() },
            "Add-on Helpdesk needs a rebuild for this gorca version.",
        ),
    ] {
        let mut f = fixture();
        let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
            "",
            LoadCause::Startup,
        ))));
        drop(fx);
        let fx = f.control(ControlMsg::Plugin(notice.clone()));
        assert_eq!(spoken(&fx), [text], "{key} on by default");
        let mut f = fixture();
        let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
            &format!("[report]\n{key} = false\n"),
            LoadCause::Startup,
        ))));
        drop(fx);
        let fx = f.control(ControlMsg::Plugin(notice));
        assert!(spoken(&fx).is_empty(), "{key} off is silent");
    }
    let mut f = fixture();
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[report]\naddon_found = false\naddon_changed = false\naddon_incompatible = false\n",
        LoadCause::Startup,
    ))));
    drop(fx);
    let fx = f.control(ControlMsg::Plugin(PluginNotice::TrustFileUnusable));
    assert_eq!(
        spoken(&fx),
        ["The add-on trust file is unusable; third-party add-ons are off."]
    );
}

/// S7: add-on notices that arrive before the startup settings snapshot wait for it, so
/// `report.addon_*` is already loaded (never spoken from defaults).
#[test]
fn startup_addon_notices_wait_for_the_settings_snapshot() {
    let name: std::sync::Arc<str> = "Helpdesk".into();
    let notice = PluginNotice::AddonFound { name };
    let mut f = fixture();
    let fx = f.control(ControlMsg::Plugin(notice.clone()));
    assert!(spoken(&fx).is_empty(), "queued before settings");
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[report]\naddon_found = false\n",
        LoadCause::Startup,
    ))));
    assert!(
        spoken(&fx).is_empty(),
        "the loaded field off silences the queued notice: {:?}",
        spoken(&fx)
    );
    let mut f = fixture();
    let fx = f.control(ControlMsg::Plugin(notice));
    assert!(spoken(&fx).is_empty(), "queued before settings");
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    assert_eq!(
        spoken(&fx),
        ["New add-on Helpdesk found, not trusted. Use gorca plugin trust to enable it."]
    );
    let mut f = fixture();
    let fx = f.control(ControlMsg::Plugin(PluginNotice::TrustFileUnusable));
    assert!(spoken(&fx).is_empty(), "queued before settings");
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    assert_eq!(
        spoken(&fx),
        ["The add-on trust file is unusable; third-party add-ons are off."]
    );
}

#[test]
fn startup_safe_mode_notice_respects_report_safe_mode() {
    let mut f = fixture_with_notices(vec![StartupNotice::SafeMode]);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    assert!(
        spoken(&fx)
            .iter()
            .any(|t| t.starts_with("gorca started in safe mode")),
        "{:?}",
        spoken(&fx)
    );
    let mut f = fixture_with_notices(vec![StartupNotice::SafeMode]);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[report]\nsafe_mode = false\n",
        LoadCause::Startup,
    ))));
    assert!(spoken(&fx).is_empty());
}
