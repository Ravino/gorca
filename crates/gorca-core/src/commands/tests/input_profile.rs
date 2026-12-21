#![allow(clippy::wildcard_enum_match_arm)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! ADR-0032 IP-3 in the Reader: the persistent toggle, its confirmations and refusals, the
//! announcement report field, session suspension state and the safe-mode off switch.

use std::time::Duration;

use gorca_config::InputProfileEdit;
use gorca_config::input_profile::{InputMode, InputProfiles, ProfileKey};
use gorca_input_api::{Chord, ModeKind, Modifiers};
use gorca_mirror::ApplyOrigin;
use gorca_model::{
    Freshness, IdentityEvidence, NodeSnapshot, PropMask, Role, SnapshotBatch, StateSet,
};

use super::*;
use crate::commands::input_profile::INPUT_PROFILE_SAVE_TIMEOUT;
use crate::mode::{BaseMode, HatchGrabs};
use crate::plugin_port::{Governor, PluginService, ScopeRunner, ScopeSpec};

fn profile_map(entries: &[(ProfileKey, InputMode)]) -> InputProfiles {
    let mut m = InputProfiles::new();
    for (k, mode) in entries {
        m.insert(k.clone(), *mode);
    }
    m
}

fn save_req(fx: &ReaderEffects) -> (u64, &InputProfileEdit) {
    fx.iter()
        .find_map(|e| match e {
            ReaderEffect::Config(ConfigRequest::SaveInputProfile(r)) => Some((r.id, &r.edit)),
            _ => None,
        })
        .expect("a SaveInputProfile request")
}

fn answer(
    f: &mut Fx,
    id: u64,
    outcome: InputProfileOutcome,
    profiles: Option<InputProfiles>,
) -> ReaderEffects {
    f.control(ControlMsg::Settings(SettingsMsg::InputProfileSaved(
        Arc::new(InputProfileSaved {
            id,
            outcome,
            profiles,
        }),
    )))
}

fn cues(fx: &ReaderEffects) -> Vec<gorca_output_api::CueId> {
    fx.iter()
        .filter_map(|e| match e {
            ReaderEffect::Cue(c) => Some(*c),
            _ => None,
        })
        .collect()
}

fn grab_sets(fx: &ReaderEffects) -> Vec<gorca_input_api::GrabSet> {
    fx.iter()
        .filter_map(|e| match e {
            ReaderEffect::SetGrabSet(g) => Some(g.clone()),
            _ => None,
        })
        .collect()
}

/// A native fixture with an application name and the default settings loaded.
fn native(name: &str, settings: &str) -> Fx {
    let mut f = fixture();
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from(name)));
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        settings,
        LoadCause::Startup,
    ))));
    f.focus(1);
    f
}

fn sync(f: &mut Fx) -> ReaderEffects {
    f.now += Duration::from_millis(50);
    f.reader.handle(ReaderMsg::Timer, f.now)
}

fn focus_role(f: &mut Fx, n: u64, role: Role, name: &str) {
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![Arc::new(
                NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
                    .with_name(Some(Arc::from(name)))
                    .with_have(PropMask::PRESENT)
                    .with_test_source(role, StateSet::empty()),
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(n) }),
        f.now,
    );
}

/// A fake plugin service whose `declares_pass` answer is fixed.
#[derive(Debug)]
struct FakePlugins(bool);

impl PluginService for FakePlugins {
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
    fn declares_pass(&self, _scope: &ScopeSpec) -> bool {
        self.0
    }
}

/// A fake service that records the scope passed to `declares_pass`.
#[derive(Debug)]
struct CapturePlugins(std::sync::Mutex<Option<ScopeSpec>>);

impl PluginService for CapturePlugins {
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
    fn declares_pass(&self, scope: &ScopeSpec) -> bool {
        *self.0.lock().unwrap() = Some(scope.clone());
        true
    }
}

/// S2 / ADR-0032 UP-3: the toggle's `declares_pass` scope carries the application's verified
/// evidence, same-uid and terminal facts (the inputs the daemon's classifier uses), so a T3
/// application plugin declaring pass keys is seen and writes `addon-keys-off`.
#[test]
fn the_toggle_scope_carries_the_third_party_application_evidence() {
    let mut f = native("gedit", "");
    f.reader
        .dir
        .set_app_exe(app(), Some(&Arc::<str>::from("gedit")));
    let ev = IdentityEvidence::Exe {
        name: "gedit".into(),
        path: "/usr/bin/gedit".into(),
    };
    f.reader.dir.set_app_evidence(app(), &ev);
    f.reader.dir.set_app_same_uid(app(), true);
    f.reader.dir.set_app_has_terminal(app(), true);
    let seen = Arc::new(CapturePlugins(std::sync::Mutex::new(None)));
    f.reader.plugins = Some(Arc::clone(&seen) as Arc<dyn PluginService>);
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    let (id, edit) = save_req(&fx);
    assert!(matches!(
        edit,
        InputProfileEdit::Set(_, InputMode::AddonKeysOff)
    ));
    let scope = seen
        .0
        .lock()
        .unwrap()
        .clone()
        .expect("declares_pass called");
    assert!(!scope.doc);
    assert_eq!(scope.evidence, ev);
    assert!(scope.same_uid);
    assert!(
        scope.has_terminal,
        "the terminal latch reaches the classifier"
    );
    let _ = answer(
        &mut f,
        id,
        InputProfileOutcome::Written,
        Some(profile_map(&[])),
    );
}

#[test]
fn the_toggle_pins_an_app_writes_one_row_and_removes_it_next_time() {
    let mut f = native("Game", "");
    let key = ProfileKey::app("name:Game").unwrap();
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    assert!(
        spoken(&fx).is_empty(),
        "the write answers first: {:?}",
        spoken(&fx)
    );
    assert!(
        fx.iter().any(|e| matches!(e, ReaderEffect::ArmTimer(_))),
        "the write has a deadline"
    );
    let (id, edit) = save_req(&fx);
    assert!(
        matches!(edit, InputProfileEdit::Set(k, InputMode::PinFocus) if *k == key),
        "the toggle writes pin-focus for the unverified app key"
    );
    // While the write is in flight a second toggle says so and writes nothing.
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    assert_eq!(spoken(&fx), ["saving, try again in a moment"]);
    assert!(fx.iter().all(|e| !matches!(e, ReaderEffect::Config(_))));
    // The confirmation is command feedback: spoken, not a report cue (UP-8).
    let fx = answer(
        &mut f,
        id,
        InputProfileOutcome::Written,
        Some(profile_map(&[(key.clone(), InputMode::PinFocus)])),
    );
    assert_eq!(spoken(&fx), ["Focus mode pinned for Game"]);
    assert!(
        cues(&fx).is_empty(),
        "no input-pinned cue for the toggle: {:?}",
        cues(&fx)
    );
    assert!(f.reader.cmd.input_pin_active);
    // Already pinned: the next toggle removes the entry.
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    let (id, edit) = save_req(&fx);
    assert!(
        matches!(edit, InputProfileEdit::Remove(k) if *k == key),
        "the toggle removes the existing row"
    );
    let fx = answer(
        &mut f,
        id,
        InputProfileOutcome::Written,
        Some(InputProfiles::new()),
    );
    assert_eq!(spoken(&fx), ["Input profile removed for Game"]);
    assert!(!f.reader.cmd.input_pin_active);
    assert!(f.reader.cmd.input_profiles.is_empty());
}

#[test]
fn the_toggle_uses_the_verified_identity_and_its_display_name() {
    let mut f = fixture();
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Firefox")));
    f.reader
        .dir
        .set_app_exe(app(), Some(&Arc::<str>::from("firefox-esr")));
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    f.focus(1);
    let key = ProfileKey::app("firefox-esr").unwrap();
    assert!(key.verified());
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    let (id, edit) = save_req(&fx);
    assert!(
        matches!(edit, InputProfileEdit::Set(k, InputMode::PinFocus) if *k == key),
        "a verified executable is the app key"
    );
    let fx = answer(
        &mut f,
        id,
        InputProfileOutcome::Written,
        Some(profile_map(&[(key, InputMode::PinFocus)])),
    );
    assert_eq!(spoken(&fx), ["Focus mode pinned for Firefox"]);
    assert_eq!(
        f.reader.input_profile_explain().as_deref(),
        Some("input profile: pinned focus for application Firefox (firefox-esr)")
    );
}

#[test]
fn the_toggle_writes_addon_keys_off_when_an_addon_declares_a_pass_set() {
    let mut f = native("Game", "");
    f.reader.plugins = Some(Arc::new(FakePlugins(true)));
    let key = ProfileKey::app("name:Game").unwrap();
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    let (id, edit) = save_req(&fx);
    assert!(
        matches!(edit, InputProfileEdit::Set(k, InputMode::AddonKeysOff) if *k == key),
        "an add-on with a pass set gets addon-keys-off, never pin-focus"
    );
    let fx = answer(
        &mut f,
        id,
        InputProfileOutcome::Written,
        Some(profile_map(&[(key.clone(), InputMode::AddonKeysOff)])),
    );
    assert_eq!(spoken(&fx), ["Add-on keys off for Game"]);
    assert!(cues(&fx).is_empty(), "addon-keys-off is silent (UP-8)");
    assert!(f.reader.cmd.input_addon_off);
    assert!(!f.reader.cmd.input_pin_active);
    // An existing entry of either mode is removed, not switched.
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    let (id, edit) = save_req(&fx);
    assert!(matches!(edit, InputProfileEdit::Remove(k) if *k == key));
    let fx = answer(
        &mut f,
        id,
        InputProfileOutcome::Written,
        Some(InputProfiles::new()),
    );
    assert_eq!(spoken(&fx), ["Input profile removed for Game"]);
}

#[test]
fn a_write_refusal_is_spoken_and_leaves_the_map_alone() {
    let key = ProfileKey::app("name:Game").unwrap();
    for (outcome, text) in [
        (
            InputProfileOutcome::FileChanged,
            "not saved: settings file changed on disk",
        ),
        (
            InputProfileOutcome::NewerSchema,
            "not saved: settings file is from a newer version",
        ),
        (InputProfileOutcome::Failed, "settings could not be saved"),
        (
            InputProfileOutcome::OutcomeUnknown,
            "save outcome unknown: the settings file may have been saved",
        ),
    ] {
        let mut f = native("Game", "");
        let fx = f.run(CoreCmd::InputProfileToggle, 1);
        let (id, _) = save_req(&fx);
        let fx = answer(
            &mut f,
            id,
            outcome,
            Some(profile_map(&[(key.clone(), InputMode::PinFocus)])),
        );
        assert_eq!(spoken(&fx), [text], "{outcome:?}");
        assert!(f.reader.cmd.input_profiles.is_empty(), "{outcome:?}");
        assert!(f.reader.cmd.input_profile_pending.is_none(), "{outcome:?}");
        // A late answer with no pending write is ignored.
        let fx = answer(
            &mut f,
            id,
            InputProfileOutcome::Written,
            Some(profile_map(&[(key.clone(), InputMode::PinFocus)])),
        );
        assert!(spoken(&fx).is_empty(), "{outcome:?}");
    }
}

#[test]
fn a_toggle_write_with_no_answer_times_out_and_frees_the_toggle() {
    let mut f = native("Game", "");
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    let (id, _) = save_req(&fx);
    let fx = f
        .reader
        .handle(ReaderMsg::Timer, f.now + INPUT_PROFILE_SAVE_TIMEOUT / 2);
    assert!(spoken(&fx).is_empty(), "not expired yet");
    let fx = f
        .reader
        .handle(ReaderMsg::Timer, f.now + INPUT_PROFILE_SAVE_TIMEOUT);
    assert_eq!(spoken(&fx), ["settings could not be saved"]);
    assert!(f.reader.cmd.input_profile_pending.is_none());
    // The late answer no longer changes anything.
    let fx = answer(
        &mut f,
        id,
        InputProfileOutcome::Written,
        Some(profile_map(&[(
            ProfileKey::app("name:Game").unwrap(),
            InputMode::PinFocus,
        )])),
    );
    assert!(spoken(&fx).is_empty());
    assert!(f.reader.cmd.input_profiles.is_empty());
    // The next toggle works again.
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    let _ = save_req(&fx);
}

#[test]
fn an_answer_with_a_stale_request_id_is_dropped() {
    let mut f = native("Game", "");
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    let (id, _) = save_req(&fx);
    let fx = answer(&mut f, id + 1, InputProfileOutcome::Written, None);
    assert!(spoken(&fx).is_empty());
    assert!(f.reader.cmd.input_profile_pending.is_some());
    let fx = answer(
        &mut f,
        id,
        InputProfileOutcome::Written,
        Some(InputProfiles::new()),
    );
    assert_eq!(spoken(&fx), ["Focus mode pinned for Game"]);
}

#[test]
fn the_toggle_is_not_available_with_no_focus_a_secret_or_gorca_itself() {
    // No focus.
    let mut f = fixture();
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    assert_eq!(spoken(&fx), ["Not available here"]);
    assert!(fx.iter().all(|e| !matches!(e, ReaderEffect::Config(_))));
    // A secret focus.
    let mut f = native("Game", "");
    focus_role(&mut f, 2, Role::PasswordEntry, "Password");
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    assert_eq!(spoken(&fx), ["Not available here"]);
    assert!(fx.iter().all(|e| !matches!(e, ReaderEffect::Config(_))));
    // The gorca process itself.
    let mut f = native("gorca", "");
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    assert_eq!(spoken(&fx), ["Not available here"]);
    assert!(fx.iter().all(|e| !matches!(e, ReaderEffect::Config(_))));
    // A gorca modal mode owns the keys (learn mode / pass-next-key).
    let mut f = native("Game", "");
    f.reader.mode = Mode::InputHelp {
        resume: BaseMode::Focus,
    };
    let mut fx = ReaderEffects::default();
    f.reader.profile_toggle(&mut fx);
    assert_eq!(spoken(&fx), ["Not available here"]);
    assert!(fx.iter().all(|e| !matches!(e, ReaderEffect::Config(_))));
    f.reader.mode = Mode::PassThrough {
        scope: crate::mode::PassScope::OneKey,
        resume: BaseMode::Focus,
    };
    let mut fx = ReaderEffects::default();
    f.reader.profile_toggle(&mut fx);
    assert_eq!(spoken(&fx), ["Not available here"]);
}

#[test]
fn safe_mode_turns_input_profiles_off_and_the_toggle_unavailable() {
    let row = "[[input.profile]]\napp = \"name:Game\"\nmode = \"pin-focus\"\n";
    // Startup notice: the profile loaded from the file is not applied.
    let mut f = fixture_with_notices(vec![StartupNotice::SafeMode]);
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Game")));
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        row,
        LoadCause::Startup,
    ))));
    f.focus(1);
    assert!(!f.reader.cmd.input_pin_active, "safe mode: the pin is off");
    assert_eq!(f.reader.lookup_focused().1.effective, None);
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    assert_eq!(spoken(&fx), ["Not available here"]);
    assert!(fx.iter().all(|e| !matches!(e, ReaderEffect::Config(_))));
    // Entering safe mode at runtime also drops an active pin (M11).
    let mut f = native("Game", row);
    assert!(f.reader.cmd.input_pin_active);
    let mut fx = ReaderEffects::default();
    f.reader.set_profiles_safe_mode(&mut fx);
    let _fx = sync(&mut f);
    assert!(!f.reader.cmd.input_pin_active);
    let fx = f.run(CoreCmd::InputProfileToggle, 1);
    assert_eq!(spoken(&fx), ["Not available here"]);
}

#[test]
fn the_report_field_announces_a_pin_once_per_entry_and_addon_keys_off_is_silent() {
    use gorca_config::InputProfileReport;
    // Default: one input-pinned cue per entry.
    let mut f = native("Game", "");
    assert_eq!(
        f.reader.settings().report.input_profile,
        InputProfileReport::Cue
    );
    let key = ProfileKey::app("name:Game").unwrap();
    f.reader
        .cmd
        .input_profiles
        .insert(key.clone(), InputMode::PinFocus);
    let fx = sync(&mut f);
    assert_eq!(cues(&fx), [gorca_output_api::CueId::InputPinned]);
    assert!(spoken(&fx).is_empty());
    // Still in the same scope: no second cue.
    let fx = sync(&mut f);
    assert!(cues(&fx).is_empty() && spoken(&fx).is_empty());
    // Leaving the scope and entering again announces again.
    f.reader.cmd.input_profiles.remove(&key);
    let _ = sync(&mut f);
    f.reader
        .cmd
        .input_profiles
        .insert(key.clone(), InputMode::PinFocus);
    let fx = sync(&mut f);
    assert_eq!(cues(&fx), [gorca_output_api::CueId::InputPinned]);
    // `word` says "pinned" instead of the cue.
    let mut f = native("Game", "[report]\ninput_profile = \"word\"\n");
    assert_eq!(
        f.reader.settings().report.input_profile,
        InputProfileReport::Word
    );
    f.reader
        .cmd
        .input_profiles
        .insert(key.clone(), InputMode::PinFocus);
    let fx = sync(&mut f);
    assert_eq!(spoken(&fx), ["pinned"]);
    assert!(cues(&fx).is_empty());
    // `off` is silent.
    let mut f = native("Game", "[report]\ninput_profile = \"off\"\n");
    assert_eq!(
        f.reader.settings().report.input_profile,
        InputProfileReport::Off
    );
    f.reader
        .cmd
        .input_profiles
        .insert(key.clone(), InputMode::PinFocus);
    let fx = sync(&mut f);
    assert!(spoken(&fx).is_empty() && cues(&fx).is_empty());
    assert!(f.reader.cmd.input_pin_active);
    // addon-keys-off is silent and the pass sets go inactive.
    let mut f = native("Game", "");
    f.reader
        .cmd
        .input_profiles
        .insert(key, InputMode::AddonKeysOff);
    let fx = sync(&mut f);
    assert!(spoken(&fx).is_empty() && cues(&fx).is_empty());
    assert!(f.reader.cmd.input_addon_off);
    assert!(!f.reader.cmd.input_pin_active);
}

#[test]
fn the_pinned_grab_set_replaces_the_ordinary_set_and_never_grabs_the_other_keys() {
    let mut f = fixture();
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Game")));
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::Startup,
    ))));
    f.reader.keys = ModeKeys {
        modifiers: vec![0xff63],
        commands: vec![Chord {
            keysym: 0xff52,
            modifiers: Modifiers::empty(),
        }],
        hatch: vec![
            HatchGrabs {
                mode: ModeKind::Focus,
                plain: vec![Chord {
                    keysym: 0xffc1,
                    modifiers: Modifiers::CONTROL | Modifiers::MOD1,
                }],
                exact: vec![],
            },
            HatchGrabs {
                mode: ModeKind::Browse,
                plain: vec![Chord {
                    keysym: 0xffc2,
                    modifiers: Modifiers::CONTROL | Modifiers::MOD1,
                }],
                exact: vec![],
            },
            HatchGrabs {
                mode: ModeKind::Review,
                plain: vec![Chord {
                    keysym: 0xffc3,
                    modifiers: Modifiers::CONTROL | Modifiers::MOD1,
                }],
                exact: vec![],
            },
        ],
        ..ModeKeys::default()
    };
    f.focus(1);
    let plain = f.reader.current_grabs();
    assert!(plain.modifiers.contains(&0xff63));
    assert!(
        plain.chords.iter().any(|c| c.keysym == 0xff52),
        "the ordinary Focus set grabs the command chord"
    );
    let key = ProfileKey::app("name:Game").unwrap();
    f.reader.cmd.input_profiles.insert(key, InputMode::PinFocus);
    let fx = sync(&mut f);
    let sets = grab_sets(&fx);
    let last = sets.last().expect("a grab set follows the pin");
    assert!(
        last.modifiers.contains(&0xff63),
        "the gorca modifier stays grabbed"
    );
    assert!(
        last.chords.iter().any(|c| {
            c.keysym == 0xffc1 && c.modifiers == (Modifiers::CONTROL | Modifiers::MOD1)
        }),
        "the Focus hatch chord is grabbed: {:?}",
        last.chords
    );
    assert!(
        last.chords.iter().all(|c| c.keysym != 0xff52),
        "no ordinary command chord is grabbed"
    );
    assert!(
        last.chords
            .iter()
            .all(|c| c.keysym != 0xffc2 && c.keysym != 0xffc3),
        "only hatch chords of the current mode: {:?}",
        last.chords
    );
    assert!(!last.grab_all);
}

#[test]
fn a_hand_edit_reloads_the_map_and_ends_the_pin() {
    let mut f = native(
        "Game",
        "[[input.profile]]\napp = \"name:Game\"\nmode = \"pin-focus\"\n",
    );
    assert!(f.reader.cmd.input_pin_active);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "",
        LoadCause::FileChanged,
    ))));
    assert!(!f.reader.cmd.input_pin_active);
    assert!(f.reader.cmd.input_profiles.is_empty());
    assert!(!grab_sets(&fx).is_empty(), "the grab set follows the map");
}

#[test]
fn the_explain_line_names_the_active_profile_and_its_origin() {
    const FIREFOX: &str = "[profile]\nname = \"Firefox\"\ntrigger = [{ app = { name = [\"firefox\"] } }]\n[speech]\nrate = 70\n";
    let layers = |global: Option<&str>, files: &[(&str, &str)]| {
        use gorca_config::profiles::{ExtSchema, ProfileLoader, build_layers};
        let l = load(global, &Presets::builtin());
        let files: Vec<(String, String)> = files
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect();
        let b = build_layers(
            &l.patch,
            l.hash,
            &files,
            &ExtSchema::new(),
            &mut ProfileLoader::new(),
        );
        assert!(b.diags.is_empty(), "{:?}", b.diags);
        Arc::new(b)
    };
    let global = "[[input.profile]]\napp = \"name:Firefox\"\nmode = \"pin-focus\"\n";
    let mut f = fixture();
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Firefox")));
    let mut l = (*loaded(global, LoadCause::Startup)).clone();
    l.profiles = Some(layers(Some(global), &[("firefox", FIREFOX)]));
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
    f.focus(1);
    assert_eq!(
        f.reader.input_profile_explain().as_deref(),
        Some("input profile: pinned focus for application Firefox (name:Firefox)")
    );
    let said = spoken(&f.run(CoreCmd::ProfilesAnnounce, 2));
    assert_eq!(
        said,
        [
            "profiles in effect: Firefox. input profile: pinned focus for application Firefox (name:Firefox)"
        ]
    );
    // No profile for a second application: no extra line.
    let mut g = fixture();
    g.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Signal")));
    let mut l = (*loaded("", LoadCause::Startup)).clone();
    l.profiles = Some(layers(None, &[("firefox", FIREFOX)]));
    g.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
    g.focus(1);
    assert_eq!(g.reader.input_profile_explain(), None);
}
