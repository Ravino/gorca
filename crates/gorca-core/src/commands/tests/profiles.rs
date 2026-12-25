// SPDX-License-Identifier: GPL-3.0-or-later
//! ADR-0016 slices P4 and P5 in the Reader: the profile key from the focus, the published
//! snapshot, edits that go to the focused application's profile, the chords and their commands
//! (section 6.1).

use std::collections::BTreeSet;

use gorca_config::profiles::{
    BuiltLayers, DiskView, ExtSchema, ProfileLoader, ProfileMode, SavePlan, SaveRefusal,
    build_layers,
};
use gorca_model::DocId;

use super::*;
use crate::DocNotice;
use crate::WebEffect;
use crate::browse::{Scope, WebMode};
use crate::mode::{ModeMsg, WebCursor};

const FIREFOX: &str = "[profile]\nname = \"Firefox\"\ntrigger = [{ app = { name = [\"firefox\"] } }]\n[speech]\nrate = 70\n";

fn layers(global: Option<&str>, files: &[(&str, &str)]) -> Arc<BuiltLayers> {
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
}

fn deliver(f: &mut Fx, global: Option<&str>, files: &[(&str, &str)], cause: LoadCause) {
    let mut l = (*loaded(global.unwrap_or(""), cause)).clone();
    l.profiles = Some(layers(global, files));
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
}

/// A Reader with profiles loaded and application `app_name` focused.
fn pf(app_name: &str, global: Option<&str>, files: &[(&str, &str)]) -> Fx {
    let mut f = fixture();
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from(app_name)));
    deliver(&mut f, global, files, LoadCause::Startup);
    f.focus(1);
    f
}

fn rename(f: &mut Fx, name: &str) -> ReaderEffects {
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from(name)));
    f.reader.handle(ReaderMsg::Timer, f.now)
}

fn rate(f: &Fx) -> u8 {
    f.reader.settings().speech.rate
}

fn said(fx: &ReaderEffects) -> String {
    spoken(fx).join(" | ")
}

#[allow(clippy::wildcard_enum_match_arm)] // a test helper that looks for one effect kind
fn requests(fx: &ReaderEffects) -> Vec<&ConfigRequest> {
    fx.iter()
        .filter_map(|e| match e {
            ReaderEffect::Config(r) => Some(r),
            _ => None,
        })
        .collect()
}

#[test]
fn the_focused_applications_profile_applies_and_the_voice_is_set_before_speech() {
    let mut f = pf("Signal", None, &[("firefox", FIREFOX)]);
    assert_eq!(rate(&f), 50);
    let fx = rename(&mut f, "Firefox");
    assert_eq!(rate(&f), 70, "the App trigger matched");
    // SW-3: the new levels reach the lane before anything spoken in the same message.
    let first = fx
        .iter()
        .position(|e| matches!(e, ReaderEffect::SpeechCtl(SpeechCtl::SetParams(_))));
    assert!(first.is_some(), "{fx:?}");
    assert!(
        fx.iter()
            .position(|e| matches!(e, ReaderEffect::Speak(_)))
            .is_none_or(|s| first.unwrap_or(usize::MAX) < s)
    );
    let fx = rename(&mut f, "Signal");
    assert_eq!(rate(&f), 50);
    assert!(matches!(
        ctls(&fx).as_slice(),
        [SpeechCtl::SetParams(VoiceLevels { rate: 50, .. })]
    ));
    // Triggers are matched as the profile says: case-insensitively, exactly.
    rename(&mut f, "FIREFOX");
    assert_eq!(rate(&f), 70);
    rename(&mut f, "firefox-esr");
    assert_eq!(rate(&f), 50);
}

#[test]
fn the_snapshot_is_published_and_its_generation_bumps_on_every_change() {
    let mut f = pf("Firefox", None, &[("firefox", FIREFOX)]);
    let g0 = f.reader.profile_snapshot().unwrap().generation;
    f.run(CoreCmd::SpeechRateUp, 1);
    let g1 = f.reader.profile_snapshot().unwrap().generation;
    assert!(g1 > g0, "an edit publishes a new snapshot");
    f.run(CoreCmd::ProfilesSuspend, 1);
    let s = f.reader.profile_snapshot().unwrap();
    assert!(s.generation > g1);
    assert_eq!(s.mode, ProfileMode::Suspended);
    f.run(CoreCmd::ProfilesCycle, 1);
    assert!(f.reader.profile_snapshot().unwrap().generation > s.generation);
    f.run(CoreCmd::ProfilesEditTargetCycle, 1);
    let c = f.reader.profile_counters().unwrap();
    assert!(c.switches > 0);
}

#[test]
fn a_rate_change_goes_to_the_focused_applications_profile_and_leaves_other_apps_alone() {
    let mut f = pf("Firefox", None, &[]);
    let fx = f.run(CoreCmd::SpeechRateUp, 1);
    // PE-1: the first edit creates the profile, announced once, and the target is named.
    assert_eq!(said(&fx), "rate 55, new profile for Firefox. for Firefox");
    assert_eq!(rate(&f), 55);
    let snap = f.reader.profile_snapshot().unwrap();
    assert_eq!(snap.deltas.created.len(), 1);
    assert!(
        snap.deltas.base.is_empty(),
        "the global profile is untouched"
    );
    // Again: the same target within the burst stays short.
    let fx = f.run(CoreCmd::SpeechRateUp, 1);
    assert_eq!(said(&fx), "rate 60");
    // Signal keeps the global rate.
    rename(&mut f, "Signal");
    assert_eq!(rate(&f), 50);
    rename(&mut f, "Firefox");
    assert_eq!(
        rate(&f),
        60,
        "the unsaved profile edit is back with the focus"
    );
}

#[test]
fn person_level_keys_always_go_to_the_global_profile() {
    let mut f = pf("Firefox", None, &[("firefox", FIREFOX)]);
    // `echo.*` is a privacy key: global even though an application profile exists.
    let fx = f.run(CoreCmd::EchoTypedWordsToggle, 1);
    assert_eq!(said(&fx), "speak typed words on, globally");
    let snap = f.reader.profile_snapshot().unwrap();
    assert!(!snap.deltas.base.is_empty());
    assert!(snap.deltas.profiles.is_empty());
    rename(&mut f, "Signal");
    assert!(f.reader.settings().echo.typed_words, "applies everywhere");
}

#[test]
fn the_edit_target_cycle_sends_edits_to_global_and_says_so() {
    let mut f = pf("Firefox", None, &[("firefox", FIREFOX)]);
    let fx = f.run(CoreCmd::ProfilesEditTargetCycle, 1);
    assert_eq!(
        said(&fx),
        "to the global settings",
        "no site outside a document"
    );
    let fx = f.run(CoreCmd::SpeechRateUp, 1);
    assert_eq!(said(&fx), "rate 75, globally; Firefox keeps its own value");
    // The profile still wins for Firefox; the global value changed for the others.
    assert_eq!(rate(&f), 70);
    rename(&mut f, "Signal");
    assert_eq!(rate(&f), 75);
    // Round: global -> application.
    rename(&mut f, "Firefox");
    let fx = f.run(CoreCmd::ProfilesEditTargetCycle, 1);
    assert_eq!(said(&fx), "to the Firefox profile");
}

#[test]
fn a_document_gets_a_site_target_and_a_site_profile() {
    // Put the Reader in a document of host web.example.
    let docs = Arc::new(crate::DocDirectory::new());
    let join = Arc::new(crate::WebJoin::new());
    let mut g = fixture();
    g.reader = g.reader.with_web(docs, join);
    g.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Firefox")));
    deliver(&mut g, None, &[], LoadCause::Startup);
    g.focus(1);
    g.reader.web.as_mut().unwrap().mode = WebMode::Browse {
        doc: DocId(1),
        cur: WebCursor {
            node: gorca_model::DocNodeId::from_parts(0, 0),
            local: 0,
        },
        scope: Scope::Document,
        sticky: false,
    };
    g.reader.set_document_host(Some(Arc::from("web.example")));
    g.reader.handle(ReaderMsg::Timer, g.now);
    let fx = g.run(CoreCmd::ProfilesEditTargetCycle, 1);
    assert_eq!(said(&fx), "to the profile of web.example");
    let fx = g.run(CoreCmd::SpeechRateUp, 1);
    assert!(said(&fx).contains("for web.example"), "{}", said(&fx));
    assert_eq!(rate(&g), 55);
    // Another host of the same application does not get the site's rate.
    g.reader.set_document_host(Some(Arc::from("other.example")));
    g.reader.handle(ReaderMsg::Timer, g.now);
    assert_eq!(rate(&g), 50);
    g.reader.set_document_host(Some(Arc::from("web.example")));
    g.reader.handle(ReaderMsg::Timer, g.now);
    assert_eq!(rate(&g), 55);
}

const MODE_FOCUS: &str = "[profile]\nname = \"Focus\"\ntrigger = [{ app = { name = [\"firefox\"] } }]\n[browse]\nmode_default = \"focus\"\n";

#[test]
fn mode_default_resolves_from_the_profiles_and_is_latched_per_document() {
    let mut f = pf("Firefox", None, &[("focus", MODE_FOCUS)]);
    f.reader = f.reader.with_web(
        Arc::new(crate::DocDirectory::new()),
        Arc::new(crate::WebJoin::new()),
    );
    let doc1 = DocId(1);
    assert_eq!(
        f.reader.doc_mode_default(doc1, app()),
        gorca_config::ModeDefault::Focus
    );
    // A new load changes the default for documents first focused afterwards (DL-1).
    deliver(&mut f, None, &[], LoadCause::FileChanged);
    assert_eq!(
        f.reader.doc_mode_default(doc1, app()),
        gorca_config::ModeDefault::Focus,
        "an open document keeps the mode default it started with"
    );
    assert_eq!(
        f.reader.doc_mode_default(DocId(2), app()),
        gorca_config::ModeDefault::Browse
    );
    // DL-1 exception: `browse.refresh` re-latches the focused document from the new snapshot.
    f.reader.relatch_doc_mode_default(doc1, app());
    assert_eq!(
        f.reader.doc_mode_default(doc1, app()),
        gorca_config::ModeDefault::Browse
    );
}

#[test]
fn site_profile_matches_the_document_path_for_values_and_mode_default() {
    const SITE: &str = "[profile]\nname = \"Docs\"\ntrigger = [{ site = { app = { name = [\"firefox\"] }, host = \"web.example\", path = \"/docs/*\" } }]\n[browse]\nmode_default = \"focus\"\n[speech]\nrate = 60\n";
    let mut f = pf("Firefox", None, &[("docs", SITE)]);
    let docs = Arc::new(crate::DocDirectory::new());
    let join = Arc::new(crate::WebJoin::new());
    f.reader = f.reader.with_web(docs, join);
    f.reader.web.as_mut().unwrap().mode = WebMode::Browse {
        doc: DocId(1),
        cur: WebCursor {
            node: gorca_model::DocNodeId::from_parts(0, 0),
            local: 0,
        },
        scope: Scope::Document,
        sticky: false,
    };
    assert_eq!(rate(&f), 50);
    let site = |path: Option<&str>| {
        Some(gorca_config::profiles::SiteAddress {
            origin: Arc::from("https://web.example"),
            host: Arc::from("web.example"),
            path: path.map(Arc::from),
        })
    };
    f.reader.handle(
        ReaderMsg::Doc(DocNotice::Site {
            doc: DocId(1),
            site: site(Some("/docs/start")),
        }),
        f.now,
    );
    assert_eq!(rate(&f), 60, "the path matched the site trigger");
    assert_eq!(
        f.reader.doc_mode_default(DocId(1), app()),
        gorca_config::ModeDefault::Focus
    );
    f.reader.handle(
        ReaderMsg::Doc(DocNotice::Site {
            doc: DocId(1),
            site: site(Some("/other")),
        }),
        f.now,
    );
    assert_eq!(rate(&f), 50, "another path on the same host does not match");
    assert_eq!(
        f.reader.doc_mode_default(DocId(2), app()),
        gorca_config::ModeDefault::Browse
    );
}

#[test]
fn a_site_mode_default_is_not_latched_before_the_url_arrives() {
    const SITE: &str = "[profile]\nname = \"Docs\"\ntrigger = [{ site = { app = { name = [\"firefox\"] }, host = \"web.example\" } }]\n[browse]\nmode_default = \"focus\"\n";
    let mut f = pf("Firefox", None, &[("docs", SITE)]);
    let docs = Arc::new(crate::DocDirectory::new());
    let join = Arc::new(crate::WebJoin::new());
    f.reader = f.reader.with_web(docs, join);
    let doc = DocId(1);
    // First focus arrives before the URL: the document has no site facts yet.
    assert_eq!(
        f.reader.first_focus_default(doc, app()),
        gorca_config::ModeDefault::Browse
    );
    assert!(
        f.reader
            .web
            .as_ref()
            .is_some_and(|b| !b.doc_defaults.contains_key(&doc)),
        "the latch waits for the site facts"
    );
    // The URL notice arrives afterwards (host web.example matches the site profile).
    f.reader.handle(
        ReaderMsg::Doc(DocNotice::Site {
            doc,
            site: Some(gorca_config::profiles::SiteAddress {
                origin: Arc::from("https://web.example"),
                host: Arc::from("web.example"),
                path: None,
            }),
        }),
        f.now,
    );
    assert_eq!(
        f.reader.first_focus_default(doc, app()),
        gorca_config::ModeDefault::Focus,
        "the site profile's mode_default applies once the URL is known"
    );
    assert_eq!(
        f.reader.doc_mode_default(doc, app()),
        gorca_config::ModeDefault::Focus
    );
    // DL-1: once latched, a later profile load does not change the open document.
    deliver(&mut f, None, &[], LoadCause::FileChanged);
    assert_eq!(
        f.reader.doc_mode_default(doc, app()),
        gorca_config::ModeDefault::Focus
    );
}

#[test]
fn saving_the_mode_default_writes_the_current_mode_and_latches_the_document() {
    let mut f = pf("Firefox", None, &[]);
    f.reader = f.reader.with_web(
        Arc::new(crate::DocDirectory::new()),
        Arc::new(crate::WebJoin::new()),
    );
    let fx = f.run(CoreCmd::BrowseSaveModeDefault, 1);
    assert_eq!(said(&fx), "no web page is focused");
    f.reader.web.as_mut().unwrap().mode = WebMode::Focus {
        doc: DocId(1),
        node: gorca_model::DocNodeId::from_parts(0, 0),
        cause: crate::browse::FocusCause::Manual,
        resume: WebCursor {
            node: gorca_model::DocNodeId::from_parts(0, 0),
            local: 0,
        },
        scope: Scope::Document,
    };
    let fx = f.run(CoreCmd::BrowseSaveModeDefault, 1);
    let text = said(&fx);
    assert!(text.contains("saved as the default"), "{text}");
    assert!(text.contains("for Firefox"), "{text}");
    let snap = f.reader.profile_snapshot().unwrap();
    assert_eq!(
        snap.deltas.created.len(),
        1,
        "a profile was created for Firefox"
    );
    assert_eq!(
        f.reader.settings().browse.mode_default,
        gorca_config::ModeDefault::Focus
    );
    // DL-1 exception: the current document is latched at the saved value even when the
    // profile layers are suspended and a new document starts from the default (browse) mode.
    f.run(CoreCmd::ProfilesSuspend, 1);
    assert_eq!(
        f.reader.doc_mode_default(DocId(1), app()),
        gorca_config::ModeDefault::Focus
    );
    assert_eq!(
        f.reader.doc_mode_default(DocId(2), app()),
        gorca_config::ModeDefault::Browse
    );
}

#[test]
fn saving_the_mode_default_to_the_site_target_creates_a_site_profile() {
    let mut f = pf("Firefox", None, &[]);
    let docs = Arc::new(crate::DocDirectory::new());
    let join = Arc::new(crate::WebJoin::new());
    f.reader = f.reader.with_web(docs, join);
    f.reader.web.as_mut().unwrap().mode = WebMode::Browse {
        doc: DocId(1),
        cur: WebCursor {
            node: gorca_model::DocNodeId::from_parts(0, 0),
            local: 0,
        },
        scope: Scope::Document,
        sticky: false,
    };
    f.reader.set_document_site(
        Some(Arc::from("web.example")),
        Some(Arc::from("/docs/intro")),
    );
    f.reader.handle(ReaderMsg::Timer, f.now);
    let fx = f.run(CoreCmd::ProfilesEditTargetCycle, 1);
    assert!(said(&fx).contains("web.example"), "{}", said(&fx));
    f.reader.web.as_mut().unwrap().mode = WebMode::Focus {
        doc: DocId(1),
        node: gorca_model::DocNodeId::from_parts(0, 0),
        cause: crate::browse::FocusCause::Manual,
        resume: WebCursor {
            node: gorca_model::DocNodeId::from_parts(0, 0),
            local: 0,
        },
        scope: Scope::Document,
    };
    let fx = f.run(CoreCmd::BrowseSaveModeDefault, 1);
    let text = said(&fx);
    assert!(text.contains("saved as the default"), "{text}");
    assert!(text.contains("web.example"), "{text}");
    let snap = f.reader.profile_snapshot().unwrap();
    assert!(
        snap.deltas
            .created
            .values()
            .any(|p| p.has_trigger(gorca_config::profiles::TriggerKind::Site)),
        "a site profile was created"
    );
    assert_eq!(
        f.reader.doc_mode_default(DocId(1), app()),
        gorca_config::ModeDefault::Focus
    );
}

#[test]
fn context_changes_use_prewarmed_keys_and_never_fold_on_the_key_path() {
    let focus_mode = "[profile]\nname = \"Forms\"\ntrigger = [{ context = \"focus-mode\" }]\n[verbosity]\nlevel = \"verbose\"\n";
    let mut f = fixture();
    f.reader = f.reader.with_web(
        Arc::new(crate::DocDirectory::new()),
        Arc::new(crate::WebJoin::new()),
    );
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Firefox")));
    deliver(&mut f, None, &[("forms", focus_mode)], LoadCause::Startup);
    f.reader.web.as_mut().unwrap().mode = WebMode::Browse {
        doc: DocId(1),
        cur: WebCursor {
            node: gorca_model::DocNodeId::from_parts(0, 0),
            local: 0,
        },
        scope: Scope::Document,
        sticky: false,
    };
    let fx = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(1) }),
        f.now,
    );
    // The Reader asked the config task to fold the keys one step away.
    let reqs = requests(&fx);
    let Some(ConfigRequest::Prewarm(p)) = reqs.first().copied() else {
        panic!("{fx:?}")
    };
    let entries = crate::prewarm(p);
    assert_eq!(
        entries.entries.len(),
        2,
        "two distinct keys: no profile, and the focus-mode profile"
    );
    f.control(ControlMsg::Settings(SettingsMsg::Prewarm(Arc::new(
        entries,
    ))));
    let before = f.reader.profile_counters().unwrap();
    assert_eq!(before.prewarmed, 2);
    assert_eq!(
        f.reader.settings().verbosity.level,
        gorca_config::Verbosity::Normal
    );
    // gorca+Space: browse mode becomes focus mode; the key is a cache hit.
    f.reader.web.as_mut().unwrap().mode = WebMode::Focus {
        doc: DocId(1),
        node: gorca_model::DocNodeId::from_parts(0, 0),
        cause: crate::FocusCause::Manual,
        resume: WebCursor {
            node: gorca_model::DocNodeId::from_parts(0, 0),
            local: 0,
        },
        scope: Scope::Document,
    };
    f.reader.handle(ReaderMsg::Timer, f.now);
    let after = f.reader.profile_counters().unwrap();
    assert_eq!(
        f.reader.settings().verbosity.level,
        gorca_config::Verbosity::Verbose,
        "the FocusMode profile applies"
    );
    assert_eq!(after.folds, before.folds, "no fold on the key path");
    assert!(after.hits > before.hits);
}

#[test]
fn prewarm_entries_of_an_older_generation_are_dropped() {
    let mut f = pf("Firefox", None, &[("firefox", FIREFOX)]);
    let fx = f.run(CoreCmd::SpeechRateUp, 1);
    let _ = fx;
    let snap = f.reader.profile_snapshot().unwrap();
    let stale = crate::PrewarmEntries {
        generation: snap.generation - 1,
        entries: crate::prewarm(&crate::PrewarmRequest {
            snapshot: Arc::clone(&snap),
            focus: crate::ProfileFocus::default(),
        })
        .entries,
    };
    let before = f.reader.profile_counters().unwrap();
    f.control(ControlMsg::Settings(SettingsMsg::Prewarm(Arc::new(stale))));
    let after = f.reader.profile_counters().unwrap();
    assert_eq!(after.prewarmed, before.prewarmed);
    assert!(after.prewarm_dropped > before.prewarm_dropped);
}

#[test]
fn profiles_cycle_pins_automatic_profile_global_only() {
    let mut f = pf("Firefox", None, &[("firefox", FIREFOX)]);
    assert_eq!(rate(&f), 70);
    let fx = f.run(CoreCmd::ProfilesCycle, 1);
    assert_eq!(said(&fx), "profile Firefox for Firefox");
    assert_eq!(rate(&f), 70);
    let fx = f.run(CoreCmd::ProfilesCycle, 1);
    assert_eq!(said(&fx), "profiles for Firefox: global settings only");
    assert_eq!(rate(&f), 50);
    let fx = f.run(CoreCmd::ProfilesCycle, 1);
    assert_eq!(said(&fx), "profiles for Firefox: automatic");
    assert_eq!(rate(&f), 70);
}

#[test]
fn toggling_the_current_profile_switches_it_off_and_on() {
    let mut f = pf("Firefox", None, &[("firefox", FIREFOX)]);
    let fx = f.run(CoreCmd::ProfilesToggleEnabled, 1);
    assert_eq!(said(&fx), "profile Firefox off");
    assert_eq!(rate(&f), 50);
    let fx = f.run(CoreCmd::ProfilesToggleEnabled, 1);
    assert_eq!(said(&fx), "profile Firefox on");
    assert_eq!(rate(&f), 70);
    let mut g = pf("Signal", None, &[("firefox", FIREFOX)]);
    assert_eq!(
        said(&g.run(CoreCmd::ProfilesToggleEnabled, 1)),
        "no profile for Signal"
    );
}

#[test]
fn profiles_suspend_folds_only_the_surviving_layers_and_says_so() {
    let mut f = pf("Code", None, &[("firefox", FIREFOX)]);
    rename(&mut f, "Firefox");
    assert_eq!(rate(&f), 70);
    let fx = f.run(CoreCmd::ProfilesSuspend, 1);
    assert!(said(&fx).contains("profiles off"), "{}", said(&fx));
    assert_eq!(rate(&f), 50);
    let fx = f.run(CoreCmd::ProfilesSuspend, 1);
    assert!(said(&fx).contains("profiles on"));
    assert_eq!(rate(&f), 70);
}

#[test]
fn learn_mode_holds_the_triggers_and_evaluates_the_latest_focus_once_on_leaving() {
    let mut f = pf("Signal", None, &[("firefox", FIREFOX)]);
    f.run(CoreCmd::InputLearnModeToggle, 1);
    assert!(matches!(f.reader.mode(), Mode::InputHelp { .. }));
    rename(&mut f, "Firefox");
    assert_eq!(rate(&f), 50, "TR-4: not re-evaluated while in learn mode");
    f.reader
        .handle(ReaderMsg::Mode(ModeMsg::InputHelpExit), f.now);
    assert_eq!(rate(&f), 70, "evaluated once on leaving");
}

#[test]
fn announce_says_the_profile_and_where_changes_go_and_twice_the_stack() {
    let mut f = pf("Firefox", None, &[("firefox", FIREFOX)]);
    assert_eq!(
        said(&f.run(CoreCmd::ProfilesAnnounce, 1)),
        "Firefox profile, changes go to the Firefox profile"
    );
    assert_eq!(
        said(&f.run(CoreCmd::ProfilesAnnounce, 2)),
        "profiles in effect: Firefox"
    );
    let mut g = pf("Signal", None, &[("firefox", FIREFOX)]);
    assert_eq!(
        said(&g.run(CoreCmd::ProfilesAnnounce, 1)),
        "no profile for Signal, changes go to the Signal profile"
    );
    // A product row shows in the stack.
    let mut c = pf("Code", None, &[]);
    assert_eq!(
        said(&c.run(CoreCmd::ProfilesAnnounce, 2)),
        "profiles in effect: Visual Studio Code"
    );
}

#[test]
fn settings_save_names_where_it_saved_and_completes_the_snapshot() {
    let mut f = pf("Firefox", None, &[]);
    f.run(CoreCmd::SpeechRateUp, 1);
    f.run(CoreCmd::EchoTypedWordsToggle, 1);
    let fx = f.run(CoreCmd::SettingsSave, 1);
    let reqs = requests(&fx);
    let Some(ConfigRequest::SaveProfiles(req)) = reqs.first().copied() else {
        panic!("{fx:?}")
    };
    assert!(matches!(req.kind, SaveKind::All));
    // Edits are refused while the save is in flight.
    assert_eq!(
        said(&f.run(CoreCmd::SpeechRateUp, 1)),
        "saving, try again in a moment"
    );
    // The config task plans against what is on disk and reports how far it got.
    let plan = req.snapshot.plan_save(&DiskView::default()).unwrap();
    let total = plan.steps.len();
    assert_eq!(total, 2, "the global file and the new Firefox profile");
    let fx = f.control(ControlMsg::Settings(SettingsMsg::ProfilesSaved(Arc::new(
        ProfilesSaved {
            id: req.id,
            plan: Some(Arc::new(plan)),
            outcome: ProfileSaveOutcome::Written { done: total, total },
            kind: SaveKind::All,
        },
    ))));
    assert_eq!(said(&fx), "saved for Firefox, global settings");
    let snap = f.reader.profile_snapshot().unwrap();
    assert!(snap.deltas.is_empty(), "nothing is dirty after the save");
    // Nothing left to save.
    assert_eq!(said(&f.run(CoreCmd::SettingsSave, 1)), "nothing to save");
}

#[test]
fn a_refused_save_says_why_and_keeps_the_edits() {
    let mut f = pf("Firefox", None, &[]);
    f.run(CoreCmd::SpeechRateUp, 1);
    let fx = f.run(CoreCmd::SettingsSave, 1);
    let reqs = requests(&fx);
    let Some(ConfigRequest::SaveProfiles(req)) = reqs.first().copied() else {
        panic!("{fx:?}")
    };
    let snapshot = Arc::clone(&req.snapshot);
    let _ = snapshot;
    let fx = f.control(ControlMsg::Settings(SettingsMsg::ProfilesSaved(Arc::new(
        ProfilesSaved {
            id: req.id,
            plan: None,
            outcome: ProfileSaveOutcome::Refused(SaveRefusal::ChangedOnDisk(
                gorca_config::profiles::FileId::Global,
            )),
            kind: SaveKind::All,
        },
    ))));
    assert_eq!(said(&fx), "not saved: settings file changed on disk");
    assert!(!f.reader.profile_snapshot().unwrap().deltas.is_empty());
    // And the edit is allowed again.
    assert!(said(&f.run(CoreCmd::SpeechRateUp, 1)).starts_with("rate 60"));
}

#[test]
fn an_unknown_profile_save_outcome_is_not_reported_as_nothing_saved() {
    let mut f = pf("Firefox", None, &[]);
    f.run(CoreCmd::SpeechRateUp, 1);
    let fx = f.run(CoreCmd::SettingsSave, 1);
    let reqs = requests(&fx);
    let Some(ConfigRequest::SaveProfiles(req)) = reqs.first().copied() else {
        panic!("{fx:?}")
    };
    let fx = f.control(ControlMsg::Settings(SettingsMsg::ProfilesSaved(Arc::new(
        ProfilesSaved {
            id: req.id,
            plan: None,
            outcome: ProfileSaveOutcome::OutcomeUnknown { done: 0 },
            kind: SaveKind::All,
        },
    ))));
    assert_eq!(
        said(&fx),
        "save outcome unknown: the settings file may have been saved"
    );
    assert!(!f.reader.profile_snapshot().unwrap().deltas.is_empty());
    assert!(said(&f.run(CoreCmd::SpeechRateUp, 1)).starts_with("rate 60"));
}

#[test]
fn a_save_nobody_answers_stops_blocking_edits_after_a_while() {
    let mut f = pf("Firefox", None, &[]);
    f.run(CoreCmd::SpeechRateUp, 1);
    f.run(CoreCmd::SettingsSave, 1);
    assert_eq!(
        said(&f.run(CoreCmd::SpeechRateUp, 1)),
        "saving, try again in a moment"
    );
    f.now += Duration::from_secs(11);
    assert!(said(&f.run(CoreCmd::SpeechRateUp, 1)).starts_with("rate 60"));
}

#[test]
fn save_global_takes_the_profile_of_the_focused_application_not_another_ones() {
    let signal = "[profile]\nname = \"Signal\"\ntrigger = [{ app = { name = [\"signal\"] } }]\n";
    let mut f = pf("Signal", None, &[("signal", signal)]);
    f.run(CoreCmd::SpeechRateUp, 1);
    // Firefox has no profile and nothing touched: the command must not move Signal's keys.
    rename(&mut f, "Firefox");
    let fx = f.run(CoreCmd::ProfilesSaveGlobal, 1);
    assert_eq!(said(&fx), "nothing changed for Firefox in this session");
    rename(&mut f, "Signal");
    let fx = f.run(CoreCmd::ProfilesSaveGlobal, 1);
    let reqs = requests(&fx);
    let Some(ConfigRequest::SaveProfiles(req)) = reqs.first().copied() else {
        panic!("{fx:?}")
    };
    let SaveKind::Global { profile_id, .. } = &req.kind else {
        panic!("{:?}", req.kind)
    };
    assert_eq!(profile_id, "signal");
}

#[test]
fn save_global_moves_only_the_touched_keys_and_twice_applies_everywhere() {
    let signal = "[profile]\nname = \"Signal\"\ntrigger = [{ app = { name = [\"signal\"] } }]\n[verbosity]\nlevel = \"brief\"\n[speech]\nrate = 30\n";
    let mut f = pf("Firefox", None, &[("firefox", FIREFOX), ("signal", signal)]);
    f.run(CoreCmd::SpeechRateUp, 1);
    let fx = f.run(CoreCmd::ProfilesSaveGlobal, 1);
    let reqs = requests(&fx);
    let Some(ConfigRequest::SaveProfiles(req)) = reqs.first().copied() else {
        panic!("{fx:?}")
    };
    let SaveKind::Global { profile_id, focus } = &req.kind else {
        panic!("{:?}", req.kind)
    };
    assert_eq!(profile_id, "firefox");
    // The config task reads the files and plans.
    let disk = DiskView {
        global: None,
        profiles: [
            ("firefox".to_owned(), FIREFOX.to_owned()),
            ("signal".to_owned(), signal.to_owned()),
        ]
        .into_iter()
        .collect(),
    };
    let plan = req
        .snapshot
        .plan_save_global(&focus.facts(), profile_id, false, &disk)
        .unwrap();
    let total = plan.steps.len();
    let kind = req.kind.clone();
    let fx = f.control(ControlMsg::Settings(SettingsMsg::ProfilesSaved(Arc::new(
        ProfilesSaved {
            id: req.id,
            plan: Some(Arc::new(plan)),
            outcome: ProfileSaveOutcome::Written { done: total, total },
            kind,
        },
    ))));
    assert_eq!(said(&fx), "1 setting saved globally, removed from Firefox");
    // Second press within the window: the same keys leave the other profiles.
    let fx = f.run(CoreCmd::ProfilesSaveGlobal, 2);
    let reqs = requests(&fx);
    let Some(ConfigRequest::SaveProfiles(req)) = reqs.first().copied() else {
        panic!("{fx:?}")
    };
    let SaveKind::Everywhere { keys, except } = &req.kind else {
        panic!("{:?}", req.kind)
    };
    assert_eq!(except, "firefox");
    assert_eq!(keys.len(), 1);
    let disk = DiskView {
        global: Some(String::new()),
        profiles: [("signal".to_owned(), signal.to_owned())]
            .into_iter()
            .collect(),
    };
    let plan = req
        .snapshot
        .plan_apply_everywhere(keys, except, &disk)
        .unwrap();
    assert_eq!(plan.report.other_profiles_changed, ["signal"]);
    let kind = req.kind.clone();
    let total = plan.steps.len();
    let fx = f.control(ControlMsg::Settings(SettingsMsg::ProfilesSaved(Arc::new(
        ProfilesSaved {
            id: req.id,
            plan: Some(Arc::new(plan)),
            outcome: ProfileSaveOutcome::Written { done: total, total },
            kind,
        },
    ))));
    assert_eq!(said(&fx), "applies to all applications; 1 profile changed");
    // Nothing touched: nothing to move.
    let fx = f.run(CoreCmd::ProfilesSaveGlobal, 1);
    let reqs = requests(&fx);
    let Some(ConfigRequest::SaveProfiles(req)) = reqs.first().copied() else {
        panic!("{fx:?}")
    };
    let plan = req.snapshot.plan_save_global(
        &crate::ProfileFocus::default().facts(),
        "firefox",
        false,
        &DiskView::default(),
    );
    assert!(matches!(plan, Err(SaveRefusal::NothingChanged(_))));
}

#[test]
fn a_reload_keeps_unsaved_edits_and_a_new_file_changes_the_profile() {
    let mut f = pf("Firefox", None, &[("firefox", FIREFOX)]);
    f.run(CoreCmd::SpeechRateUp, 1);
    assert_eq!(rate(&f), 75);
    // The profile file is edited on disk: its rate changes, so the unsaved edit of that key is
    // dropped (HR-4 per layer).
    let edited = FIREFOX.replace("rate = 70", "rate = 40");
    deliver(
        &mut f,
        None,
        &[("firefox", &edited)],
        LoadCause::FileChanged,
    );
    assert_eq!(rate(&f), 40);
    // An unrelated reload keeps an unsaved edit.
    f.run(CoreCmd::SpeechRateUp, 1);
    deliver(
        &mut f,
        None,
        &[("firefox", &edited)],
        LoadCause::FileChanged,
    );
    assert_eq!(rate(&f), 45);
    // An explicit reload reverts everything unsaved.
    deliver(&mut f, None, &[("firefox", &edited)], LoadCause::Explicit);
    assert_eq!(rate(&f), 40);
}

#[test]
fn the_product_row_turns_off_browse_for_vs_code_and_applies_in_every_mode() {
    let mut f = pf("Code", None, &[]);
    assert!(!f.reader.settings().browse.enabled);
    f.run(CoreCmd::ProfilesSuspend, 1);
    assert!(
        !f.reader.settings().browse.enabled,
        "product rows apply under suspend"
    );
    let g = pf("Firefox", None, &[]);
    assert!(g.reader.settings().browse.enabled);
}

const CODE_BROWSE_ON: &str = "[profile]\nname = \"Code\"\ntrigger = [{ app = { name = [\"code\"] } }]\n[browse]\nenabled = true\n";

/// ADR-0016 DL-1 exception: with no document open (the app was latched off at `Appeared`),
/// `browse.refresh` still resolves the focused application and pushes the App-level re-latch,
/// so a profile that now enables browsing takes effect instead of failing before the re-latch.
#[test]
fn browse_refresh_relatches_browse_enabled_without_an_open_document() {
    let mut f = pf("Code", None, &[]);
    assert!(!f.reader.app_browse_enabled(app()));
    f.reader = f.reader.with_web(
        Arc::new(crate::DocDirectory::new()),
        Arc::new(crate::WebJoin::new()),
    );
    let fx = f.run(CoreCmd::BrowseRefresh, 1);
    assert_eq!(said(&fx), "page refresh unavailable");
    assert!(
        fx.iter()
            .any(|e| matches!(e, ReaderEffect::Web(WebEffect::Relatch { app: a }) if *a == app())),
        "the focused app is re-latched even with no document: {fx:?}"
    );
    // The profile now enables browsing for the application.
    deliver(
        &mut f,
        None,
        &[("code", CODE_BROWSE_ON)],
        LoadCause::FileChanged,
    );
    assert!(f.reader.app_browse_enabled(app()));
    let fx = f.run(CoreCmd::BrowseRefresh, 1);
    assert_eq!(said(&fx), "page refreshed");
    assert!(
        fx.iter()
            .any(|e| matches!(e, ReaderEffect::Web(WebEffect::Relatch { app: a }) if *a == app())),
        "re-latch reaches the registry: {fx:?}"
    );
    assert!(
        !fx.iter()
            .any(|e| matches!(e, ReaderEffect::Web(WebEffect::Act { .. }))),
        "no document exists to rebuild yet"
    );
}

#[test]
fn profile_chords_are_bound_once_per_preset_and_conflict_free() {
    let want = [
        ("gorca+ctrl+shift+c", "profiles.save_global"),
        ("gorca+ctrl+p", "profiles.cycle"),
        ("gorca+ctrl+shift+p", "profiles.toggle_enabled"),
        ("gorca+ctrl+alt+p", "profiles.edit_target_cycle"),
        ("gorca+shift+p", "profiles.announce"),
        ("gorca+ctrl+shift+space", "browse.save_mode_default"),
        ("gorca+ctrl+c", "settings.save"),
    ];
    for preset in ["nvda", "orca"] {
        for layout in ["desktop", "laptop"] {
            let text = format!("[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n");
            let l = load(Some(&text), &Presets::builtin());
            assert!(l.diags.is_empty(), "{preset} {layout}: {:?}", l.diags);
            let bound: Vec<(String, &str)> = l
                .keymap
                .bound()
                .map(|(_, k, c)| (k.to_string(), c))
                .collect();
            let mut chords = BTreeSet::new();
            for (chord, cmd) in want {
                let hits: Vec<_> = bound
                    .iter()
                    .filter(|(k, c)| k == chord && *c == cmd)
                    .collect();
                assert_eq!(hits.len(), 1, "{preset} {layout}: {chord} -> {cmd}");
                assert!(chords.insert(chord));
                // No other command shares the chord.
                assert_eq!(
                    bound.iter().filter(|(k, _)| k == chord).count(),
                    1,
                    "{preset} {layout}: {chord}"
                );
            }
            // `profiles.suspend` has no chord (command list only).
            assert!(!bound.iter().any(|(_, c)| *c == "profiles.suspend"));
        }
    }
}

#[test]
fn a_late_or_foreign_save_answer_is_dropped_and_a_toggle_waits_for_a_running_save() {
    let mut f = pf("Firefox", None, &[("firefox", FIREFOX)]);
    f.run(CoreCmd::SpeechRateUp, 1);
    let fx = f.run(CoreCmd::SettingsSave, 1);
    let reqs = requests(&fx);
    let Some(ConfigRequest::SaveProfiles(req)) = reqs.first().copied() else {
        panic!("{fx:?}")
    };
    // A toggle during the save is refused (it would be lost on restart).
    assert_eq!(
        said(&f.run(CoreCmd::ProfilesToggleEnabled, 1)),
        "saving, try again in a moment"
    );
    let disk = DiskView {
        global: None,
        profiles: [("firefox".to_owned(), FIREFOX.to_owned())]
            .into_iter()
            .collect(),
    };
    let plan = req.snapshot.plan_save(&disk).unwrap();
    let total = plan.steps.len();
    let answer = |id: u64, plan: SavePlan| {
        ControlMsg::Settings(SettingsMsg::ProfilesSaved(Arc::new(ProfilesSaved {
            id,
            plan: Some(Arc::new(plan)),
            outcome: ProfileSaveOutcome::Written { done: total, total },
            kind: SaveKind::All,
        })))
    };
    // An answer of another request changes nothing and says nothing.
    let fx = f.control(answer(req.id + 7, plan.clone()));
    assert!(fx.is_empty(), "{fx:?}");
    assert!(!f.reader.profile_snapshot().unwrap().deltas.is_empty());
    // The answer it waits for completes the save.
    let fx = f.control(answer(req.id, plan.clone()));
    assert_eq!(said(&fx), "saved for Firefox");
    // After a reload that cleared the wait, a late answer is dropped too.
    f.run(CoreCmd::SpeechRateUp, 1);
    f.run(CoreCmd::SettingsSave, 1);
    deliver(
        &mut f,
        None,
        &[("firefox", FIREFOX)],
        LoadCause::FileChanged,
    );
    let fx = f.control(answer(req.id + 1, plan));
    assert!(fx.is_empty(), "{fx:?}");
}

#[test]
fn control_save_reply_survives_a_watcher_reload() {
    let mut f = pf("Signal", None, &[]);
    f.run(CoreCmd::SpeechRateUp, 1);
    let (tx, mut rx) = gorca_rt::mpsc::channel(4);
    let fx = f.control(ControlMsg::Control(Box::new(ControlRequest {
        op: ControlOp::Save,
        reply: tx,
    })));
    let reqs = requests(&fx);
    let Some(ConfigRequest::SaveProfiles(req)) = reqs.first().copied() else {
        panic!("{fx:?}")
    };
    let id = req.id;
    let plan = req
        .snapshot
        .plan_save(&DiskView {
            global: None,
            profiles: std::collections::BTreeMap::new(),
        })
        .unwrap();
    let total = plan.steps.len();
    // The watcher can deliver a reload between the Save request and its answer (a content
    // edit written its file immediately): the Control1 reply must still be delivered.
    deliver(&mut f, None, &[], LoadCause::FileChanged);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::ProfilesSaved(Arc::new(
        ProfilesSaved {
            id,
            plan: Some(Arc::new(plan)),
            outcome: ProfileSaveOutcome::Written { done: total, total },
            kind: SaveKind::All,
        },
    ))));
    assert!(said(&fx).is_empty(), "Control1 save must be silent: {fx:?}");
    assert_eq!(
        rx.try_recv(),
        Ok(ControlReply::Diags(Vec::new())),
        "the Control1 save reply was dropped"
    );
    assert!(f.reader.profile_snapshot().unwrap().deltas.is_empty());
}

#[test]
fn control1_rename_only_is_saved_by_the_manual_save_command() {
    let mut f = pf("Signal", None, &[("firefox", FIREFOX)]);
    let (tx, mut rx) = gorca_rt::mpsc::channel(4);
    let fx = f.control(ControlMsg::Control(Box::new(ControlRequest {
        op: ControlOp::RenameProfile {
            id: "firefox".to_owned(),
            name: "Browser".to_owned(),
        },
        reply: tx,
    })));
    assert!(
        !requests(&fx)
            .iter()
            .any(|r| matches!(r, ConfigRequest::SaveProfiles(_))),
        "a rename does not write: {fx:?}"
    );
    assert_eq!(rx.try_recv(), Ok(ControlReply::Diags(Vec::new())));
    // The manual Save command must see the pure rename and write the profile file.
    let fx = f.run(CoreCmd::SettingsSave, 1);
    let req = requests(&fx).into_iter().find_map(|r| match r {
        ConfigRequest::SaveProfiles(req) => Some(req),
        ConfigRequest::Reload
        | ConfigRequest::Save(_)
        | ConfigRequest::SaveInputProfile(_)
        | ConfigRequest::Prewarm(_) => None,
    });
    let Some(req) = req else {
        panic!("a pure rename was lost by settings.save: {fx:?}")
    };
    let disk = DiskView {
        global: None,
        profiles: [("firefox".to_owned(), FIREFOX.to_owned())]
            .into_iter()
            .collect(),
    };
    let plan = req.snapshot.plan_save(&disk).unwrap();
    assert_eq!(plan.steps.len(), 1);
    assert!(
        plan.steps[0].text.contains("name = \"Browser\""),
        "{}",
        plan.steps[0].text
    );
    let total = plan.steps.len();
    let fx = f.control(ControlMsg::Settings(SettingsMsg::ProfilesSaved(Arc::new(
        ProfilesSaved {
            id: req.id,
            plan: Some(Arc::new(plan)),
            outcome: ProfileSaveOutcome::Written { done: total, total },
            kind: SaveKind::All,
        },
    ))));
    assert_eq!(said(&fx), "saved for Browser");
    assert!(f.reader.profile_snapshot().unwrap().deltas.is_empty());
}

#[test]
fn control1_rename_only_is_saved_by_control_save_silently() {
    let mut f = pf("Signal", None, &[("firefox", FIREFOX)]);
    let (tx, _rx) = gorca_rt::mpsc::channel(4);
    let fx = f.control(ControlMsg::Control(Box::new(ControlRequest {
        op: ControlOp::RenameProfile {
            id: "firefox".to_owned(),
            name: "Browser".to_owned(),
        },
        reply: tx,
    })));
    assert!(
        !requests(&fx)
            .iter()
            .any(|r| matches!(r, ConfigRequest::SaveProfiles(_))),
        "{fx:?}"
    );
    let (tx, mut rx) = gorca_rt::mpsc::channel(4);
    let fx = f.control(ControlMsg::Control(Box::new(ControlRequest {
        op: ControlOp::Save,
        reply: tx,
    })));
    let req = requests(&fx).into_iter().find_map(|r| match r {
        ConfigRequest::SaveProfiles(req) => Some(req),
        ConfigRequest::Reload
        | ConfigRequest::Save(_)
        | ConfigRequest::SaveInputProfile(_)
        | ConfigRequest::Prewarm(_) => None,
    });
    let Some(req) = req else {
        panic!("Control1 Save lost a pure rename: {fx:?}")
    };
    let disk = DiskView {
        global: None,
        profiles: [("firefox".to_owned(), FIREFOX.to_owned())]
            .into_iter()
            .collect(),
    };
    let plan = req.snapshot.plan_save(&disk).unwrap();
    let total = plan.steps.len();
    let fx = f.control(ControlMsg::Settings(SettingsMsg::ProfilesSaved(Arc::new(
        ProfilesSaved {
            id: req.id,
            plan: Some(Arc::new(plan)),
            outcome: ProfileSaveOutcome::Written { done: total, total },
            kind: SaveKind::All,
        },
    ))));
    assert!(
        said(&fx).is_empty(),
        "CTL-4: Control1 save is silent: {fx:?}"
    );
    assert_eq!(rx.try_recv(), Ok(ControlReply::Diags(Vec::new())));
    assert!(f.reader.profile_snapshot().unwrap().deltas.is_empty());
}

#[test]
fn control1_delete_only_is_saved_and_schedules_the_file_deletion() {
    let mut f = pf("Signal", None, &[("firefox", FIREFOX)]);
    let (tx, mut rx) = gorca_rt::mpsc::channel(4);
    let fx = f.control(ControlMsg::Control(Box::new(ControlRequest {
        op: ControlOp::DeleteProfile {
            id: "firefox".to_owned(),
        },
        reply: tx,
    })));
    assert!(
        !requests(&fx)
            .iter()
            .any(|r| matches!(r, ConfigRequest::SaveProfiles(_))),
        "{fx:?}"
    );
    assert_eq!(rx.try_recv(), Ok(ControlReply::Diags(Vec::new())));
    let fx = f.run(CoreCmd::SettingsSave, 1);
    let req = requests(&fx).into_iter().find_map(|r| match r {
        ConfigRequest::SaveProfiles(req) => Some(req),
        ConfigRequest::Reload
        | ConfigRequest::Save(_)
        | ConfigRequest::SaveInputProfile(_)
        | ConfigRequest::Prewarm(_) => None,
    });
    let Some(req) = req else {
        panic!("a pure delete was lost by settings.save: {fx:?}")
    };
    let disk = DiskView {
        global: None,
        profiles: [("firefox".to_owned(), FIREFOX.to_owned())]
            .into_iter()
            .collect(),
    };
    let plan = req.snapshot.plan_save(&disk).unwrap();
    assert!(gorca_config::control::plan_deletes(&plan, "firefox"));
    let total = plan.steps.len();
    let fx = f.control(ControlMsg::Settings(SettingsMsg::ProfilesSaved(Arc::new(
        ProfilesSaved {
            id: req.id,
            plan: Some(Arc::new(plan)),
            outcome: ProfileSaveOutcome::Written { done: total, total },
            kind: SaveKind::All,
        },
    ))));
    assert_eq!(said(&fx), "saved for Firefox");
    assert!(f.reader.profile_snapshot().unwrap().deltas.is_empty());
}

#[test]
fn safe_mode_control1_saves_global_settings_and_refuses_profile_mutations() {
    let global = "[speech]\nrate = 40\n";
    let mut f = fixture_with_notices(vec![StartupNotice::SafeMode]);
    let mut l = (*loaded(global, LoadCause::Startup)).clone();
    // In safe mode the config task loads no user profile files.
    l.profiles = Some(layers(Some(global), &[]));
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
    // A global L5 edit is allowed and silent (CTL-4).
    let (tx, mut rx) = gorca_rt::mpsc::channel(4);
    let fx = f.control(ControlMsg::Control(Box::new(ControlRequest {
        op: ControlOp::Set {
            target: "global".to_owned(),
            key: "speech.rate".to_owned(),
            value: gorca_config::Value::Int(77),
        },
        reply: tx,
    })));
    assert!(spoken(&fx).is_empty(), "CTL-4: {fx:?}");
    assert_eq!(rx.try_recv(), Ok(ControlReply::Diags(Vec::new())));
    // A profile mutation is refused with the documented safe-mode diagnostic.
    let (tx, mut rx) = gorca_rt::mpsc::channel(4);
    let fx = f.control(ControlMsg::Control(Box::new(ControlRequest {
        op: ControlOp::Set {
            target: "profile:firefox".to_owned(),
            key: "speech.rate".to_owned(),
            value: gorca_config::Value::Int(60),
        },
        reply: tx,
    })));
    assert!(spoken(&fx).is_empty(), "CTL-4: {fx:?}");
    match rx.try_recv() {
        Ok(ControlReply::Diags(d)) => assert!(
            d.iter().any(|x| x.code == "safe-mode"),
            "expected a safe-mode refusal, got {d:?}"
        ),
        other => panic!("unexpected reply: {other:?}"),
    }
    // Control1 Save plans against the global file and writes only that file.
    let (tx, mut rx) = gorca_rt::mpsc::channel(4);
    let fx = f.control(ControlMsg::Control(Box::new(ControlRequest {
        op: ControlOp::Save,
        reply: tx,
    })));
    let req = requests(&fx).into_iter().find_map(|r| match r {
        ConfigRequest::SaveProfiles(req) => Some(req),
        ConfigRequest::Reload
        | ConfigRequest::Save(_)
        | ConfigRequest::SaveInputProfile(_)
        | ConfigRequest::Prewarm(_) => None,
    });
    let Some(req) = req else {
        panic!("safe-mode Control1 Save did not reach the config task: {fx:?}")
    };
    let disk = DiskView {
        global: Some(global.to_owned()),
        profiles: std::collections::BTreeMap::new(),
    };
    let plan = req.snapshot.plan_save(&disk).unwrap();
    assert_eq!(plan.steps.len(), 1);
    assert!(plan.steps[0].text.contains("rate = 77"));
    let saved_global = plan.steps[0].text.clone();
    let total = plan.steps.len();
    let fx = f.control(ControlMsg::Settings(SettingsMsg::ProfilesSaved(Arc::new(
        ProfilesSaved {
            id: req.id,
            plan: Some(Arc::new(plan)),
            outcome: ProfileSaveOutcome::Written { done: total, total },
            kind: SaveKind::All,
        },
    ))));
    assert!(spoken(&fx).is_empty(), "CTL-4: {fx:?}");
    assert_eq!(rx.try_recv(), Ok(ControlReply::Diags(Vec::new())));
    assert!(f.reader.profile_snapshot().unwrap().deltas.is_empty());
    // The command path (`settings.save`) saves the global edit too, not "nothing to save".
    let (tx, _rx) = gorca_rt::mpsc::channel(4);
    let _ = f.control(ControlMsg::Control(Box::new(ControlRequest {
        op: ControlOp::Set {
            target: "global".to_owned(),
            key: "speech.rate".to_owned(),
            value: gorca_config::Value::Int(88),
        },
        reply: tx,
    })));
    let fx = f.run(CoreCmd::SettingsSave, 1);
    let req = requests(&fx).into_iter().find_map(|r| match r {
        ConfigRequest::SaveProfiles(req) => Some(req),
        ConfigRequest::Reload
        | ConfigRequest::Save(_)
        | ConfigRequest::SaveInputProfile(_)
        | ConfigRequest::Prewarm(_) => None,
    });
    let Some(req) = req else {
        panic!("safe-mode settings.save did not emit SaveProfiles: {fx:?}")
    };
    assert!(matches!(req.kind, SaveKind::All));
    let disk = DiskView {
        global: Some(saved_global),
        profiles: std::collections::BTreeMap::new(),
    };
    let plan = req.snapshot.plan_save(&disk).unwrap();
    assert_eq!(plan.steps.len(), 1);
    assert!(plan.steps[0].text.contains("rate = 88"));
}

// ---- M13 (ADR-0017 PI-2): dictionary scope on focus, suspend, safe mode and extensions ----

fn dict_layer(pattern: &str, replace: &str) -> std::sync::Arc<gorca_speech::dict::CompiledLayer> {
    let rule = gorca_speech::dict::Rule {
        id: 1,
        kind: gorca_speech::dict::RuleKind::Word,
        pattern: pattern.to_owned(),
        replace: replace.to_owned(),
        case: false,
        lang: None,
    };
    std::sync::Arc::new(
        gorca_speech::dict::compile_rules(&[rule], gorca_speech::dict::Limits::default())
            .expect("rule compiles"),
    )
}

fn text_snapshot(dicts: gorca_speech::dict::DictSet) -> std::sync::Arc<gorca_speech::TextSnapshot> {
    text_snapshot_with(dicts, gorca_speech::symbols::SymbolTables::default())
}

fn text_snapshot_with(
    dicts: gorca_speech::dict::DictSet,
    symbols: gorca_speech::symbols::SymbolTables,
) -> std::sync::Arc<gorca_speech::TextSnapshot> {
    std::sync::Arc::new(gorca_speech::TextSnapshot::new(
        std::sync::Arc::new(symbols),
        std::sync::Arc::new(dicts),
    ))
}

fn symbolize_word(reader: &Reader, text: &str) -> String {
    let mut u = crate::present::message("", gorca_model::UttId(900), gorca_model::Epoch(1));
    u.segments.clear();
    u.segments.push(gorca_model::Segment::new(
        Arc::from(text),
        gorca_model::SegmentKind::Text,
    ));
    reader
        .symbolize(u)
        .segments
        .first()
        .map(|s| s.text.to_string())
        .unwrap_or_default()
}

fn scope_profiles(reader: &Reader) -> Vec<String> {
    reader
        .text_runtime()
        .map(|rt| rt.scope.profiles.iter().map(ToString::to_string).collect())
        .unwrap_or_default()
}

fn scope_extensions(reader: &Reader) -> Vec<String> {
    reader
        .text_runtime()
        .map(|rt| {
            rt.scope
                .extensions
                .iter()
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn profile_dictionary_layers_follow_the_active_profile_and_suspend() {
    let profile = format!(
        "{FIREFOX}[[dictionary]]\nmatch = \"word\"\npattern = \"zorba\"\nreplace = \"profile-z\"\n"
    );
    let mut f = pf("Firefox", None, &[("firefox", &profile)]);
    let mut dicts = gorca_speech::dict::DictSet::default();
    dicts.set_profile("firefox", dict_layer("zorba", "profile-z"));
    f.control(ControlMsg::Settings(SettingsMsg::Text(text_snapshot(
        dicts,
    ))));
    assert_eq!(scope_profiles(&f.reader), ["firefox"]);
    assert_eq!(symbolize_word(&f.reader, "zorba"), "profile-z");

    // Suspend turns D2 off; the layer stays in the snapshot and returns on resume.
    f.run(CoreCmd::ProfilesSuspend, 1);
    assert!(scope_profiles(&f.reader).is_empty());
    assert_eq!(symbolize_word(&f.reader, "zorba"), "zorba");
    f.run(CoreCmd::ProfilesSuspend, 1);
    assert_eq!(scope_profiles(&f.reader), ["firefox"]);
    assert_eq!(symbolize_word(&f.reader, "zorba"), "profile-z");

    // Unfocusing switches to another application: the Firefox profile leaves the scope.
    rename(&mut f, "Signal");
    assert!(scope_profiles(&f.reader).is_empty());
    assert_eq!(symbolize_word(&f.reader, "zorba"), "zorba");
}

#[test]
fn safe_mode_disables_profile_and_extension_dictionary_layers() {
    let profile = format!(
        "{FIREFOX}[[dictionary]]\nmatch = \"word\"\npattern = \"zorba\"\nreplace = \"profile-z\"\n"
    );
    let layers = layers(None, &[("firefox", &profile)]);
    let Fx {
        reader,
        writer,
        epoch,
        now,
    } = fixture();
    let mut f = Fx {
        reader: reader.with_startup_notices(vec![StartupNotice::SafeMode]),
        writer,
        epoch,
        now,
    };
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Firefox")));
    let mut l = (*loaded("", LoadCause::Startup)).clone();
    l.profiles = Some(layers);
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
    f.focus(1);
    let mut dicts = gorca_speech::dict::DictSet::default();
    dicts.set_profile("firefox", dict_layer("zorba", "profile-z"));
    dicts.add_extension_layer("ext-a", dict_layer("zorba", "ext-z"));
    f.control(ControlMsg::Settings(SettingsMsg::Text(text_snapshot(
        dicts,
    ))));
    let rt = f.reader.text_runtime().expect("runtime");
    assert!(rt.scope.profiles.is_empty());
    assert!(rt.scope.extensions.is_empty());
    assert!(!rt.scope.enabled);
    assert_eq!(symbolize_word(&f.reader, "zorba"), "zorba");
}

#[test]
fn extension_dictionary_layers_follow_the_focused_application() {
    use gorca_config::profiles::{
        ExtManifestKind, ExtTier, ProfileLoader, build_layers_with, merge_contributions,
        parse_extension_manifest,
    };
    let manifest = "name = \"ext-a\"\n[matcher]\napp_name = [\"Firefox\"]\n";
    let mut ext = parse_extension_manifest(
        "ext-a/ext.toml",
        manifest,
        ExtManifestKind::ExtToml,
        ExtTier::FirstParty,
    );
    assert!(ext.diags.is_empty(), "{:?}", ext.diags);
    ext.state = gorca_config::profiles::ExtState::Active;
    let ext_layers = merge_contributions([ext]);
    let g = load(None, &Presets::builtin());
    let built = build_layers_with(
        &g.patch,
        g.hash,
        &[],
        &ext_layers,
        &mut ProfileLoader::new(),
    );
    let mut f = fixture();
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Firefox")));
    let mut l = (*loaded("", LoadCause::Startup)).clone();
    l.profiles = Some(Arc::new(built));
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
    f.focus(1);
    let mut dicts = gorca_speech::dict::DictSet::default();
    dicts.add_extension_layer("ext-a", dict_layer("zorba", "ext-z"));
    f.control(ControlMsg::Settings(SettingsMsg::Text(text_snapshot(
        dicts,
    ))));
    assert_eq!(scope_extensions(&f.reader), ["ext-a"]);
    assert_eq!(symbolize_word(&f.reader, "zorba"), "ext-z");
    rename(&mut f, "Signal");
    assert!(scope_extensions(&f.reader).is_empty());
    assert_eq!(symbolize_word(&f.reader, "zorba"), "zorba");
}

#[test]
fn more_specific_profile_dictionary_layer_wins_over_a_generic_one() {
    const GENERIC: &str = "[profile]\nname = \"Firefox generic\"\ntrigger = [{ app = { name = [\"fire*\"] } }]\n[[dictionary]]\nmatch = \"word\"\npattern = \"zorba\"\nreplace = \"generic-rule\"\n";
    const SPECIFIC: &str = "[profile]\nname = \"Firefox specific\"\ntrigger = [{ app = { name = [\"firefox\"] } }]\n[[dictionary]]\nmatch = \"word\"\npattern = \"zorba\"\nreplace = \"specific-rule\"\n";
    let mut f = pf(
        "Firefox",
        None,
        &[("generic", GENERIC), ("specific", SPECIFIC)],
    );
    let mut dicts = gorca_speech::dict::DictSet::default();
    dicts.set_profile("generic", dict_layer("zorba", "generic-rule"));
    dicts.set_profile("specific", dict_layer("zorba", "specific-rule"));
    f.control(ControlMsg::Settings(SettingsMsg::Text(text_snapshot(
        dicts,
    ))));
    assert_eq!(
        scope_profiles(&f.reader),
        ["specific", "generic"],
        "D2 applies the most specific profile first"
    );
    assert_eq!(
        symbolize_word(&f.reader, "zorba"),
        "specific-rule",
        "the specific profile's rule consumes the span first (DL-2/DL-3)"
    );
}

fn deliver_ext_state(f: &mut Fx, state: gorca_config::profiles::ext_manifest::ExtState) {
    use gorca_config::profiles::{
        ExtManifestKind, ExtTier, ProfileLoader, build_layers_with, merge_contributions,
        parse_extension_manifest,
    };
    let manifest = "name = \"ext-a\"\n[matcher]\napp_name = [\"Firefox\"]\n";
    let mut ext = parse_extension_manifest(
        "ext-a/ext.toml",
        manifest,
        ExtManifestKind::ExtToml,
        ExtTier::FirstParty,
    );
    assert!(ext.diags.is_empty(), "{:?}", ext.diags);
    ext.state = state;
    let ext_layers = merge_contributions([ext]);
    let g = load(None, &Presets::builtin());
    let built = build_layers_with(
        &g.patch,
        g.hash,
        &[],
        &ext_layers,
        &mut ProfileLoader::new(),
    );
    let mut l = (*loaded("", LoadCause::Startup)).clone();
    l.profiles = Some(Arc::new(built));
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
}

fn ext_symbols() -> gorca_speech::symbols::SymbolTables {
    use gorca_speech::symbols::{SymbolLayer, SymbolLayers};
    let layers = SymbolLayers::default()
        .with_extension(
            SymbolLayer::new("en", "!\text-a-bang\tall\tnever\n", "ext-a.dic")
                .with_extension("ext-a"),
        )
        .with_user(SymbolLayer::new(
            "en",
            "~\tuser-tilde\tall\tnever\n",
            "user-en.dic",
        ));
    SymbolTables::build(&layers)
}
use gorca_speech::symbols::SymbolTables;

#[test]
fn symbol_layers_follow_the_focused_application_and_extension_state() {
    use gorca_config::profiles::ext_manifest::ExtState;
    let mut f = fixture();
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Firefox")));
    deliver_ext_state(&mut f, ExtState::Active);
    f.focus(1);
    f.control(ControlMsg::Settings(SettingsMsg::Text(text_snapshot_with(
        gorca_speech::dict::DictSet::default(),
        ext_symbols(),
    ))));
    assert_eq!(scope_extensions(&f.reader), ["ext-a"]);
    let rt = f.reader.text_runtime().expect("runtime");
    assert_eq!(rt.symbols.table_for("en").process("!", 3), "ext-a-bang");
    assert_eq!(rt.symbols.table_for("en").process("~", 3), "user-tilde");

    // Another focused application does not get the extension's symbol table.
    rename(&mut f, "Signal");
    assert!(scope_extensions(&f.reader).is_empty());
    let rt = f.reader.text_runtime().expect("runtime");
    assert_eq!(rt.symbols.table_for("en").char_name('!'), Some("bang"));
    assert_eq!(rt.symbols.table_for("en").process("~", 3), "user-tilde");

    // Disabled, faulted and unloaded extensions contribute neither D5 nor S2.
    for state in [ExtState::Disabled, ExtState::Faulted, ExtState::Unloaded] {
        let mut f = fixture();
        f.reader
            .dir
            .set_app_name(app(), Some(&Arc::<str>::from("Firefox")));
        deliver_ext_state(&mut f, state);
        f.focus(1);
        let mut dicts = gorca_speech::dict::DictSet::default();
        dicts.add_extension_layer("ext-a", dict_layer("zorba", "ext-z"));
        f.control(ControlMsg::Settings(SettingsMsg::Text(text_snapshot_with(
            dicts,
            ext_symbols(),
        ))));
        assert!(scope_extensions(&f.reader).is_empty(), "{state:?}");
        let rt = f.reader.text_runtime().expect("runtime");
        assert_eq!(
            rt.symbols.table_for("en").char_name('!'),
            Some("bang"),
            "{state:?}"
        );
        assert_eq!(symbolize_word(&f.reader, "zorba"), "zorba", "{state:?}");
    }
}

#[test]
fn safe_mode_uses_shipped_symbol_tables_only_and_dictionaries_off_keeps_symbols() {
    let layers = layers(None, &[]);
    let Fx {
        reader,
        writer,
        epoch,
        now,
    } = fixture();
    let mut f = Fx {
        reader: reader.with_startup_notices(vec![StartupNotice::SafeMode]),
        writer,
        epoch,
        now,
    };
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Firefox")));
    let mut l = (*loaded("", LoadCause::Startup)).clone();
    l.profiles = Some(layers);
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
    f.focus(1);
    f.control(ControlMsg::Settings(SettingsMsg::Text(text_snapshot_with(
        gorca_speech::dict::DictSet::default(),
        ext_symbols(),
    ))));
    let rt = f.reader.text_runtime().expect("runtime");
    assert!(rt.scope.safe_mode);
    assert!(rt.scope.extensions.is_empty());
    assert_eq!(rt.symbols.table_for("en").char_name('!'), Some("bang"));
    assert_eq!(rt.symbols.table_for("en").char_name('~'), Some("tilde"));

    // `speech.dictionaries = false` is not safe mode: D2/D5 dictionaries are off, but the user
    // and matching extension symbol tables still apply (DL-4).
    let mut f = fixture();
    f.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Firefox")));
    let mut l = (*loaded("[speech]\ndictionaries = false\n", LoadCause::Startup)).clone();
    l.profiles = Some(layers_with_ext("[speech]\ndictionaries = false\n"));
    f.control(ControlMsg::Settings(SettingsMsg::Loaded(Arc::new(l))));
    f.focus(1);
    let mut dicts = gorca_speech::dict::DictSet::default();
    dicts.set_profile("generic", dict_layer("zorba", "profile-z"));
    dicts.add_extension_layer("ext-a", dict_layer("zorba", "ext-z"));
    f.control(ControlMsg::Settings(SettingsMsg::Text(text_snapshot_with(
        dicts,
        ext_symbols(),
    ))));
    let rt = f.reader.text_runtime().expect("runtime");
    assert!(!rt.scope.enabled);
    assert!(!rt.scope.safe_mode);
    assert!(rt.scope.profiles.is_empty());
    assert_eq!(scope_extensions(&f.reader), ["ext-a"]);
    assert_eq!(rt.symbols.table_for("en").process("!", 3), "ext-a-bang");
    assert_eq!(rt.symbols.table_for("en").process("~", 3), "user-tilde");
    assert_eq!(symbolize_word(&f.reader, "zorba"), "zorba");
}

fn layers_with_ext(global_text: &str) -> Arc<BuiltLayers> {
    use gorca_config::profiles::{
        ExtManifestKind, ExtTier, ProfileLoader, build_layers_with, merge_contributions,
        parse_extension_manifest,
    };
    let manifest = "name = \"ext-a\"\n[matcher]\napp_name = [\"Firefox\"]\n";
    let mut ext = parse_extension_manifest(
        "ext-a/ext.toml",
        manifest,
        ExtManifestKind::ExtToml,
        ExtTier::FirstParty,
    );
    assert!(ext.diags.is_empty(), "{:?}", ext.diags);
    ext.state = gorca_config::profiles::ExtState::Active;
    let ext_layers = merge_contributions([ext]);
    let g = load(Some(global_text), &Presets::builtin());
    Arc::new(build_layers_with(
        &g.patch,
        g.hash,
        &[],
        &ext_layers,
        &mut ProfileLoader::new(),
    ))
}

#[test]
fn reader_symbolize_says_object_for_object_only_mark_with_a_runtime() {
    let mut f = pf("Signal", None, &[]);
    f.control(ControlMsg::Settings(SettingsMsg::Text(text_snapshot(
        gorca_speech::dict::DictSet::default(),
    ))));
    assert_eq!(symbolize_word(&f.reader, "\u{FFFC}"), "object");
    assert_eq!(symbolize_word(&f.reader, "\u{FEFF}\u{FFFC}"), "object");
    assert_eq!(symbolize_word(&f.reader, ""), "blank");
}

#[test]
fn a_late_site_notice_applies_the_deferred_focus_default_and_announces() {
    const SITE: &str = "[profile]\nname = \"Docs\"\ntrigger = [{ site = { app = { name = [\"firefox\"] }, host = \"web.example\" } }]\n[browse]\nmode_default = \"focus\"\n";
    let mut f = pf("Firefox", None, &[("docs", SITE)]);
    let docs = Arc::new(crate::DocDirectory::new());
    let (mut dw, read) = gorca_doc::web::channel(1);
    dw.publish();
    let (ctl, _ctl_rx) = gorca_rt::mpsc::channel(1);
    let (events, _events_rx) = gorca_rt::mpsc::channel(1);
    docs.insert(crate::doc_actor::DocHandle {
        doc: DocId(1),
        app: app(),
        root: key(1),
        engine: gorca_model::WebEngine::None,
        read,
        ctl,
        events,
        orphans: Arc::default(),
        repair_flag: Arc::default(),
        timeline: Arc::default(),
    });
    f.reader = f
        .reader
        .with_web(Arc::clone(&docs), Arc::new(crate::WebJoin::new()));
    let doc = DocId(1);
    f.reader.web.as_mut().unwrap().mode = WebMode::Browse {
        doc,
        cur: WebCursor {
            node: gorca_model::DocNodeId::from_parts(0, 0),
            local: 0,
        },
        scope: Scope::Document,
        sticky: false,
    };
    // Focus arrived before the URL: the default is not latched yet and the document is Browse.
    assert_eq!(
        f.reader.doc_mode_default(doc, app()),
        gorca_config::ModeDefault::Browse
    );
    assert!(
        !f.reader
            .web
            .as_ref()
            .is_some_and(|b| b.doc_defaults.contains_key(&doc)),
        "no latch before the URL"
    );
    let fx = f.reader.handle(
        ReaderMsg::Doc(DocNotice::Site {
            doc,
            site: Some(gorca_config::profiles::SiteAddress {
                origin: Arc::from("https://web.example"),
                host: Arc::from("web.example"),
                path: None,
            }),
        }),
        f.now,
    );
    assert!(
        matches!(
            f.reader.web.as_ref().unwrap().mode,
            WebMode::Focus { doc: d, .. } if d == doc
        ),
        "the late Site notice switches Browse to Focus: {:?}",
        f.reader.web.as_ref().unwrap().mode
    );
    assert_eq!(
        f.reader.doc_mode_default(doc, app()),
        gorca_config::ModeDefault::Focus
    );
    assert!(
        said(&fx).contains(crate::browse::ModeWord::Focus.words()),
        "the mode word is spoken with the late transition: {:?}",
        said(&fx)
    );
}

#[test]
fn r6_s2_review_follows_toggle_speaks_the_profile_note_and_held_state() {
    let firefox_off = "[profile]\nname = \"Firefox\"\ntrigger = [{ app = { name = [\"firefox\"] } }]\n[review]\nfocus_follows = false\n";
    let mut f = pf("Firefox", None, &[("firefox", firefox_off)]);
    assert!(!f.reader.settings().review.focus_follows);
    let fx = f.run(CoreCmd::ProfilesEditTargetCycle, 1);
    assert!(said(&fx).contains("global"), "{:?}", said(&fx));
    let fx = f.run(CoreCmd::ReviewFocusFollowsToggle, 1);
    let text = said(&fx);
    assert!(text.contains("review follows focus off"), "{text:?}");
    assert!(text.contains("globally"), "{text:?}");
    assert!(text.contains("keeps its own"), "{text:?}");
    assert!(
        !f.reader.settings().review.focus_follows,
        "the Firefox profile still holds its own value"
    );
}
