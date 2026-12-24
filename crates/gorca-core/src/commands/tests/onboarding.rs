// SPDX-License-Identifier: GPL-3.0-or-later
//! First-run onboarding flow (ADR-0012 §2.9, slice 0.9d3): chooser steps, practice feedback,
//! skip/resume/what's new and daemon requests.

use super::*;
use crate::commands::DaemonRequest;
use crate::directory::MirrorDirectory;
use crate::mode::{Mode, ModeKeys};
use crate::onboarding::{
    CURRENT_VERSION, Onboarding, OnboardingBoot, OnboardingNotice, OnboardingRequest,
    OnboardingState,
};
use crate::reader::{Reader, ReaderMsg};
use gorca_input_api::{KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind, ReservedKey};
use std::sync::Arc;

fn fixture_boot(boot: OnboardingBoot) -> Fx {
    let epoch = Arc::new(EpochCell::new());
    let dir = Arc::new(MirrorDirectory::new());
    let (writer, handle) = mirror();
    dir.insert(app(), &handle);
    let reader = Reader::new(Arc::clone(&epoch), dir, ModeKeys::default())
        .with_wall_clock(Arc::new(FixedClock))
        .with_onboarding_boot(boot);
    Fx {
        reader,
        writer,
        epoch,
        now: Instant::now(),
    }
}

fn startup(boot: OnboardingBoot) -> (Fx, ReaderEffects) {
    let mut f = fixture_boot(boot);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    (f, fx)
}

fn reserved(key: ReservedKey) -> ReaderMsg {
    ReaderMsg::Key(KeyIntent {
        event: KeyEvent {
            keycode: 0,
            keysym: 0,
            unichar: 0,
            modifiers: Modifiers::empty(),
            pressed: true,
        },
        kind: PressKind::Press,
        class: KeyClass::Reserved(key),
        repeat: 1,
        chord: None,
        epoch: Epoch(1),
        at: Instant::now(),
    })
}

fn press_escape() -> ReaderMsg {
    ReaderMsg::Key(KeyIntent {
        event: KeyEvent {
            keycode: 9,
            keysym: 0xff1b,
            unichar: 0,
            modifiers: Modifiers::empty(),
            pressed: true,
        },
        kind: PressKind::Press,
        class: KeyClass::PassToApp,
        repeat: 1,
        chord: None,
        epoch: Epoch(1),
        at: Instant::now(),
    })
}

fn saves(fx: &ReaderEffects) -> Vec<crate::onboarding::OnboardingUpdate> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::Daemon(DaemonRequest::Onboarding(OnboardingRequest::Save(u))) = e {
                Some((**u).clone())
            } else {
                None
            }
        })
        .collect()
}

fn last_save(fx: &ReaderEffects) -> crate::onboarding::OnboardingUpdate {
    saves(fx).pop().expect("onboarding save request")
}

fn text(fx: &ReaderEffects) -> String {
    spoken(fx).join(" ")
}

fn open_step(boot_state: OnboardingState) -> (Fx, ReaderEffects) {
    let onboarding = Onboarding {
        state: boot_state,
        ..Onboarding::default()
    };
    startup(OnboardingBoot::Tutorial {
        onboarding,
        resumed: true,
        corrupt: false,
    })
}

#[test]
fn full_tutorial_walks_language_keyboard_speech_practice_to_done() {
    let (mut f, fx) = startup(OnboardingBoot::Tutorial {
        onboarding: Onboarding::default(),
        resumed: false,
        corrupt: false,
    });
    // NotStarted -> Language persisted; language chooser opened and speaks its title/items.
    let update = last_save(&fx);
    assert_eq!(update.state, OnboardingState::Language);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    let said = text(&fx);
    assert!(said.contains("choose language"), "{said}");
    assert!(said.contains("English"), "{said}");

    // Choose English -> Keyboard.
    let fx = f.reader.handle(reserved(ReservedKey::Accept), f.now);
    let update = last_save(&fx);
    assert_eq!(update.state, OnboardingState::Keyboard);
    assert_eq!(update.choices.language.as_deref(), Some("en"));
    let said = text(&fx);
    assert!(said.contains("keyboard"), "{said}");
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));

    // Choose the first keyboard item (NVDA desktop default modifiers) -> Speech.
    let fx = f.reader.handle(reserved(ReservedKey::Accept), f.now);
    let update = last_save(&fx);
    assert_eq!(update.state, OnboardingState::Speech);
    assert_eq!(
        update.choices.keyboard_preset,
        Some(gorca_config::Preset::Nvda)
    );
    assert_eq!(
        update.choices.keyboard_layout,
        Some(gorca_config::Layout::Desktop)
    );
    assert_eq!(
        update.choices.keyboard_modifiers.as_deref(),
        Some(
            ["Insert", "KP_Insert", "Caps_Lock"]
                .map(str::to_owned)
                .as_slice()
        )
    );
    assert!(text(&fx).contains("speech"), "{:?}", text(&fx));

    // Navigate to Slower (index 4), activate: stays at Speech and records rate 35.
    for _ in 0..4 {
        let _ = f.run(CoreCmd::ChooserNext, 1);
    }
    let fx = f.reader.handle(reserved(ReservedKey::Accept), f.now);
    let update = last_save(&fx);
    assert_eq!(update.state, OnboardingState::Speech);
    assert_eq!(update.choices.speech_rate, Some(35));
    let said = text(&fx);
    assert!(said.contains("rate 35"), "{said}");
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));

    // Last item is Continue to practice.
    let _ = f.run(CoreCmd::ChooserLast, 1);
    let fx = f.reader.handle(reserved(ReservedKey::Accept), f.now);
    let update = last_save(&fx);
    assert_eq!(update.state, OnboardingState::Practice(0));
    assert!(matches!(f.reader.mode(), Mode::Focus));
    let said = text(&fx);
    assert!(said.contains("Practice 1 of 5"), "{said}");

    // Five essential actions, each confirmed and advancing.
    let expected: [(CoreCmd, &str, OnboardingState); 5] = [
        (
            CoreCmd::InfoWhereAmI,
            "Practice 2 of 5",
            OnboardingState::Practice(1),
        ),
        (
            CoreCmd::ReviewNextLine,
            "Practice 3 of 5",
            OnboardingState::Practice(2),
        ),
        (
            CoreCmd::InputCommandList,
            "Practice 4 of 5",
            OnboardingState::Practice(3),
        ),
        (
            CoreCmd::InfoWhereAmI,
            "Practice 5 of 5",
            OnboardingState::Practice(4),
        ),
        (
            CoreCmd::InputCommandList,
            "Tutorial complete",
            OnboardingState::Done,
        ),
    ];
    let mut final_update = None;
    for (cmd, needle, expected_state) in expected {
        let fx = f.run(cmd, 1);
        let update = last_save(&fx);
        assert_eq!(update.state, expected_state, "{cmd:?}");
        if expected_state == OnboardingState::Done {
            final_update = Some(update);
        }
        let said = text(&fx);
        assert!(said.contains("Correct."), "{cmd:?}: {said}");
        assert!(said.contains(needle), "{cmd:?}: {said}");
        assert!(
            matches!(f.reader.mode(), Mode::Focus),
            "{cmd:?} left modal open"
        );
    }
    let final_update = final_update.expect("done update");
    assert_eq!(final_update.last_version.as_deref(), Some(CURRENT_VERSION));
    assert_eq!(f.reader.onboarding_state(), OnboardingState::Done);
    assert!(!f.reader.onboarding_active());
    let said = text(&f.run(CoreCmd::OnboardingStatus, 1));
    assert!(said.contains("done"), "{said}");
}

#[test]
fn escape_skips_at_any_step_with_one_spoken_confirmation() {
    for state in [
        OnboardingState::Language,
        OnboardingState::Keyboard,
        OnboardingState::Speech,
        OnboardingState::Practice(2),
    ] {
        let mut f;
        if state == OnboardingState::Language {
            (f, _) = startup(OnboardingBoot::Tutorial {
                onboarding: Onboarding::default(),
                resumed: false,
                corrupt: false,
            });
        } else {
            (f, _) = open_step(state);
        }
        let fx = f.reader.handle(press_escape(), f.now);
        let update = last_save(&fx);
        assert_eq!(update.state, OnboardingState::Skipped, "{state:?}");
        assert_eq!(update.last_version.as_deref(), Some(CURRENT_VERSION));
        assert!(!f.reader.onboarding_active());
        assert!(matches!(f.reader.mode(), Mode::Focus), "{state:?}");
        let said = text(&fx);
        assert_eq!(said.matches("Tutorial skipped").count(), 1, "{said}");
    }
}

#[test]
fn import_offer_runs_read_only_request_and_speaks_the_summary() {
    let (mut f, _) = open_step(OnboardingState::Speech);
    // Speech chooser: Import is the second-to-last item (Continue is last).
    let _ = f.run(CoreCmd::ChooserLast, 1);
    let _ = f.run(CoreCmd::ChooserPrev, 1);
    let fx = f.reader.handle(reserved(ReservedKey::Accept), f.now);
    let said = text(&fx);
    let _ = said;
    assert_eq!(f.reader.onboarding_state(), OnboardingState::Speech);
    assert!(
        fx.iter().any(|e| matches!(
            e,
            ReaderEffect::Daemon(DaemonRequest::Onboarding(OnboardingRequest::ImportOrca))
        )),
        "{fx:?}"
    );
    assert!(matches!(f.reader.mode(), Mode::Focus));
    // The daemon answers with the localized summary; it is spoken and the Speech chooser reopens.
    let fx = f.reader.handle(
        ReaderMsg::Control(ControlMsg::Onboarding(OnboardingNotice::ImportDone {
            summary: Some(Arc::from("Orca import: imported 2, skipped 3, clamped 0")),
            error: None,
        })),
        f.now,
    );
    let said = text(&fx);
    assert!(said.contains("Orca import: imported 2"), "{said}");
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert_eq!(f.reader.onboarding_state(), OnboardingState::Speech);
}

#[test]
fn whats_new_is_shown_and_dismissed_once_and_escape_persists_version() {
    let onboarding = Onboarding {
        state: OnboardingState::Done,
        last_version: None,
        ..Onboarding::default()
    };
    let (mut f, fx) = startup(OnboardingBoot::WhatsNew {
        onboarding: onboarding.clone(),
        version: CURRENT_VERSION.to_owned(),
    });
    let said = text(&fx);
    assert!(said.contains("What's new in gorca"), "{said}");
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    let fx = f.reader.handle(press_escape(), f.now);
    let update = last_save(&fx);
    assert_eq!(update.state, OnboardingState::Done);
    assert_eq!(update.last_version.as_deref(), Some(CURRENT_VERSION));
    assert!(!f.reader.onboarding_active());
    assert!(matches!(f.reader.mode(), Mode::Focus));
    let said = text(&fx);
    assert!(said.contains("closed"), "{said}");

    // Activating any item also closes and persists.
    let (mut f, _) = startup(OnboardingBoot::WhatsNew {
        onboarding,
        version: CURRENT_VERSION.to_owned(),
    });
    let fx = f.reader.handle(reserved(ReservedKey::Accept), f.now);
    let update = last_save(&fx);
    assert_eq!(update.last_version.as_deref(), Some(CURRENT_VERSION));
    assert!(!f.reader.onboarding_active());
}

#[test]
fn corrupt_boot_speaks_diagnostic_and_starts_at_language() {
    let (f, fx) = startup(OnboardingBoot::Tutorial {
        onboarding: Onboarding::default(),
        resumed: false,
        corrupt: true,
    });
    let said = text(&fx);
    assert!(said.contains("could not be read"), "{said}");
    assert!(said.contains("choose language"), "{said}");
    assert_eq!(last_save(&fx).state, OnboardingState::Language);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
}

#[test]
fn commands_start_reset_and_status_work_without_a_daemon() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::OnboardingStatus, 1);
    assert!(text(&fx).contains("not_started"), "{:?}", text(&fx));
    let fx = f.run(CoreCmd::OnboardingStart, 1);
    assert_eq!(last_save(&fx).state, OnboardingState::Language);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    let fx = f.run(CoreCmd::OnboardingReset, 1);
    let update = last_save(&fx);
    assert_eq!(update.state, OnboardingState::NotStarted);
    assert!(update.choices.is_empty());
    assert!(!f.reader.onboarding_active());
}

#[test]
fn save_failed_and_import_failed_notices_speak_localized_text() {
    let (mut f, _) = open_step(OnboardingState::Speech);
    let fx = f.reader.handle(
        ReaderMsg::Control(ControlMsg::Onboarding(OnboardingNotice::SaveFailed)),
        f.now,
    );
    assert!(text(&fx).contains("Could not save"), "{:?}", text(&fx));
    let fx = f.reader.handle(
        ReaderMsg::Control(ControlMsg::Onboarding(OnboardingNotice::ImportDone {
            summary: None,
            error: Some(Arc::from("Orca settings not found: /x")),
        })),
        f.now,
    );
    assert!(
        text(&fx).contains("Orca settings not found"),
        "{:?}",
        text(&fx)
    );
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
}

#[test]
fn practice_feedback_never_echoes_secret_node_text() {
    let (mut f, _) = open_step(OnboardingState::Practice(0));
    f.focus(1);
    // The onboarding feedback only speaks catalog words and the next prompt; the node text is
    // the command's own presentation, never repeated by the onboarding layer.
    let fx = f.run(CoreCmd::InfoWhereAmI, 1);
    let utterances = spoken(&fx);
    let last = utterances.last().expect("feedback utterance");
    assert!(last.contains("Correct."), "{last}");
    assert!(
        !last.contains("OK"),
        "node text leaked into onboarding feedback: {last}"
    );
}

#[test]
fn onboarding_config_reload_does_not_announce_settings_reloaded() {
    let (mut f, _) = open_step(OnboardingState::Keyboard);
    // The daemon patches gorca.toml after a tutorial choice; the watcher reloads FileChanged.
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[speech]\nrate = 30\n",
        LoadCause::FileChanged,
    ))));
    let said = text(&fx);
    assert!(
        !said.contains("settings reloaded") && !said.contains("Settings reloaded"),
        "onboarding self-write must stay silent: {said}"
    );
    assert_eq!(f.reader.settings().speech.rate, 30, "settings still apply");
    assert!(f.reader.onboarding_active());
    // After the tutorial ends, an external FileChanged reload is announced as before.
    let _ = f.reader.handle(press_escape(), f.now);
    assert!(!f.reader.onboarding_active());
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[speech]\nrate = 35\n",
        LoadCause::FileChanged,
    ))));
    assert!(text(&fx).contains("settings reloaded"), "{:?}", text(&fx));
    assert_eq!(f.reader.settings().speech.rate, 35);
}

#[test]
fn escape_in_a_prompt_cancels_the_prompt_and_keeps_the_tutorial() {
    use crate::mode::PromptKind;
    let (mut f, _) = open_step(OnboardingState::Practice(0));
    let mut fx = ReaderEffects::new();
    f.reader.open_prompt_kind(PromptKind::Find, &mut fx);
    assert!(matches!(f.reader.mode(), Mode::Prompt { .. }));
    // Raw Escape passes through onboarding_on_escape without skipping the tutorial.
    let fx = f.reader.handle(press_escape(), f.now);
    assert!(matches!(f.reader.mode(), Mode::Prompt { .. }));
    assert!(f.reader.prompt.is_some());
    assert!(f.reader.onboarding_active());
    assert!(saves(&fx).is_empty(), "no onboarding skip was persisted");
    // The lane's reserved Cancel closes the prompt (and still does not skip the tutorial).
    let fx = f.reader.handle(reserved(ReservedKey::Cancel), f.now);
    assert!(matches!(f.reader.mode(), Mode::Focus));
    assert!(f.reader.prompt.is_none());
    assert!(f.reader.onboarding_active());
    assert!(saves(&fx).is_empty());
    // Escape in the tutorial's own Focus practice step still skips as before.
    let fx = f.reader.handle(press_escape(), f.now);
    assert_eq!(last_save(&fx).state, OnboardingState::Skipped);
    assert!(!f.reader.onboarding_active());
}

#[test]
fn practice_does_not_advance_on_unavailable_preview_commands() {
    let (mut f, _) = open_step(OnboardingState::Practice(2));
    // `browse.map` needs the preview flags; with them off it answers unavailable and must not
    // count as completing the elements-list practice step.
    let fx = f.run(CoreCmd::BrowseMap, 1);
    assert!(!text(&fx).contains("Correct"), "{:?}", text(&fx));
    assert_eq!(f.reader.onboarding_state(), OnboardingState::Practice(2));
    assert!(saves(&fx).is_empty());
    assert!(f.reader.onboarding_active());
    // A default-available list command still completes it.
    let fx = f.run(CoreCmd::InputCommandList, 1);
    assert!(text(&fx).contains("Correct"), "{:?}", text(&fx));
    assert_eq!(last_save(&fx).state, OnboardingState::Practice(3));
}
