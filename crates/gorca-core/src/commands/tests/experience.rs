// SPDX-License-Identifier: GPL-3.0-or-later
//! Experience collection privacy gate, explicit commands, chooser ordering and reset (0.8d/e).

use std::sync::Arc;

use gorca_exp::HeuristicStore;
use gorca_input_api::ReservedKey;
use gorca_layer::{
    ChannelCode, DwellBucket, ExpEvent, HashedScopeKey, ModeCode, NodeClass, OutcomeCode,
};
use gorca_model::{Freshness, NodeSnapshot, Role, SnapshotBatch, StateSet};

use super::*;
use crate::experience::{ExperienceRuntime, current_day};
use crate::mode::Mode;

fn event(scope: HashedScopeKey, day: u32, command: u16) -> ExpEvent {
    ExpEvent {
        seq: 1,
        day,
        scope,
        mode: ModeCode::Focus.code(),
        channel: ChannelCode::Key.code(),
        command,
        prev_command: None,
        node: NodeClass {
            role: 8,
            parent_role: 0,
            depth: 0,
            flags: 0,
            children: 0,
            has_text: false,
            view_mask: 0b10,
            status: 0,
            landmark: 0,
        },
        outcome: OutcomeCode::Advanced.code(),
        dwell: DwellBucket::Under1S.code(),
        chooser_rank: None,
        item_class: 0,
    }
}

fn focus_snap(f: &mut Fx, n: u64, role: Role, states: StateSet) {
    let s = Arc::new(
        NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
            .with_name(Some(Arc::from("secret text")))
            .with_have(gorca_model::PropMask::PRESENT)
            .with_test_source(role, states),
    );
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![s],
            ..Default::default()
        },
        gorca_mirror::ApplyOrigin::Push,
    );
    f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(n) }),
        f.now,
    );
}

fn reserved_key(key: ReservedKey) -> ReaderMsg {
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

#[test]
fn experience_collects_nothing_when_off_and_gates_private_or_secret_nodes() {
    let (rt, _rx) = ExperienceRuntime::enabled_with_key(true, None, [3; 32]);
    let mut f = fixture();
    f.reader.experience = rt.clone();
    focus_snap(&mut f, 1, Role::Button, StateSet::empty());
    let _ = f.run(CoreCmd::ObjectNext, 1);
    assert_eq!(rt.counters().events, 1, "eligible navigation event");
    assert_eq!(rt.pending_events(), 1);
    assert_eq!(
        rt.scope(),
        gorca_exp::InstallKey::from_bytes([3; 32]).scope_tag(b"global")
    );

    // Password field: no event, no scope-derived event.
    let before = rt.counters().events;
    focus_snap(&mut f, 2, Role::PasswordEntry, StateSet::empty());
    let _ = f.run(CoreCmd::ObjectNext, 1);
    assert_eq!(rt.counters().events, before, "password excluded");

    // Editable text field excluded.
    focus_snap(&mut f, 3, Role::TextEntry, StateSet::EDITABLE);
    let _ = f.run(CoreCmd::ObjectNext, 1);
    assert_eq!(rt.counters().events, before, "editable excluded");

    // Terminal role excluded.
    focus_snap(&mut f, 4, Role::Terminal, StateSet::empty());
    let _ = f.run(CoreCmd::ObjectNext, 1);
    assert_eq!(rt.counters().events, before, "terminal excluded");

    // Terminal app excluded even for a button.
    focus_snap(&mut f, 5, Role::Button, StateSet::empty());
    f.reader.dir.set_app_has_terminal(app(), true);
    let _ = f.run(CoreCmd::ObjectNext, 1);
    assert_eq!(rt.counters().events, before, "terminal app excluded");
    f.reader.dir.set_app_has_terminal(app(), false);

    // Private window excluded.
    f.reader.dir.mark_private_window(key(5));
    let _ = f.run(CoreCmd::ObjectNext, 1);
    assert_eq!(rt.counters().events, before, "private window excluded");

    // Sensitive application excluded (X-5 latch).
    focus_snap(&mut f, 6, Role::Button, StateSet::empty());
    f.reader.dir.mark_app_sensitive(app());
    let _ = f.run(CoreCmd::ObjectNext, 1);
    assert_eq!(rt.counters().events, before, "sensitive app excluded");

    // Off runtime collects nothing and allocates no ring.
    let off = ExperienceRuntime::off();
    let mut g = fixture();
    g.reader.experience = off.clone();
    focus_snap(&mut g, 1, Role::Button, StateSet::empty());
    let _ = g.run(CoreCmd::ObjectNext, 1);
    assert_eq!(off.counters().events, 0);
    assert_eq!(off.pending_events(), 0);
    assert!(off.policy_snapshot().is_none());
}

#[test]
fn suggestions_are_baseline_when_off_or_cold_and_adaptive_with_explain_when_data_exists() {
    let mut off = fixture();
    let fx = off.run(CoreCmd::InfoSuggestions, 1);
    assert!(matches!(off.reader.mode(), Mode::Chooser { .. }));
    let off_titles = spoken(&fx).join(" ");
    assert!(off_titles.contains("suggestions"), "{off_titles:?}");
    let off_first = off
        .reader
        .chooser
        .as_ref()
        .and_then(|c| c.current_item())
        .map(|i| i.label.to_string());
    assert!(off_first.is_some());

    // Enabled but cold: same baseline order and no adaptive title.
    let (rt, _rx) = ExperienceRuntime::enabled_with_key(true, None, [4; 32]);
    let mut cold = fixture();
    cold.reader.experience = rt.clone();
    focus_snap(&mut cold, 1, Role::Button, StateSet::empty());
    let _ = cold.run(CoreCmd::InfoSuggestions, 1);
    let cold_first = cold
        .reader
        .chooser
        .as_ref()
        .and_then(|c| c.current_item())
        .map(|i| i.label.to_string());
    assert_eq!(cold_first, off_first, "cold start matches baseline");
    let cold_title = cold
        .reader
        .chooser
        .as_ref()
        .map(|c| c.title().rendered(gorca_i18n::language()).to_string());
    assert_eq!(cold_title.as_deref(), Some("suggestions"));

    // Publish a store where ObjectPrev (previously second) is chosen often in this context.
    let scope = rt.scope();
    let day = current_day();
    let mut store = HeuristicStore::new(scope, day);
    let prev_cmd = CoreCmd::ObjectPrev as u16;
    for _ in 0..80 {
        store
            .apply_event(&event(scope, day, prev_cmd))
            .expect("valid event");
    }
    rt.test_publish_store(store);

    let mut hot = fixture();
    hot.reader.experience = rt.clone();
    focus_snap(&mut hot, 1, Role::Button, StateSet::empty());
    let fx = hot.run(CoreCmd::InfoSuggestions, 1);
    let said = spoken(&fx).join(" ");
    assert!(said.contains("ordered by experience"), "{said:?}");
    let item = hot
        .reader
        .chooser
        .as_ref()
        .and_then(|c| c.current_item())
        .expect("first suggestion");
    assert_eq!(
        item.label.as_ref(),
        CoreCmd::ObjectPrev.spec().help_text(),
        "adaptive order puts the frequent command first"
    );
    assert!(
        item.detail
            .as_deref()
            .is_some_and(|d| !d.is_empty() && d.contains("chosen")),
        "explain reason available per item: {:?}",
        item.detail
    );
    assert_eq!(rt.counters().predict_queries, 1);
    assert!(hot.reader.experience.is_enabled());
    // No automatic speech beyond the explicit chooser presentation.
    assert!(!spoken(&fx).iter().any(|s| s.contains("secret text")));

    // Report flag off keeps adaptive ordering but drops the announcement title suffix.
    let mut quiet = fixture();
    quiet.reader.experience = rt.clone();
    Arc::make_mut(&mut quiet.reader.cmd.effective)
        .report
        .suggestions_adaptive = false;
    focus_snap(&mut quiet, 1, Role::Button, StateSet::empty());
    let _ = quiet.run(CoreCmd::InfoSuggestions, 1);
    let title = quiet
        .reader
        .chooser
        .as_ref()
        .map(|c| c.title().rendered(gorca_i18n::language()).to_string());
    assert_eq!(title.as_deref(), Some("suggestions"));
    let first = quiet
        .reader
        .chooser
        .as_ref()
        .and_then(|c| c.current_item())
        .map(|i| i.label.to_string());
    assert_eq!(
        first.as_deref(),
        Some(CoreCmd::ObjectPrev.spec().help_text())
    );
}

#[test]
fn experience_reset_chooser_resets_scope_and_announces_with_report_flag() {
    let (rt, _rx) = ExperienceRuntime::enabled_with_key(true, None, [5; 32]);
    rt.test_publish_store(HeuristicStore::new(rt.scope(), current_day()));
    let mut f = fixture();
    f.reader.experience = rt.clone();
    focus_snap(&mut f, 1, Role::Button, StateSet::empty());
    let _ = f.run(CoreCmd::ObjectNext, 1);
    assert_eq!(rt.pending_events(), 1);
    let fx = f.run(CoreCmd::ExperienceReset, 1);
    let said = spoken(&fx).join(" ");
    assert!(said.contains("reset experience data"), "{said:?}");
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    // Accept the first item (this scope).
    let fx = f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    let said = spoken(&fx).join(" ");
    assert!(said.contains("experience data reset"), "{said:?}");
    assert_eq!(rt.pending_events(), 0);
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    assert!(rt.policy_snapshot().is_some());

    // Report flag off resets silently (still resets).
    Arc::make_mut(&mut f.reader.cmd.effective)
        .report
        .experience_reset = false;
    let _ = f.run(CoreCmd::ExperienceReset, 1);
    let fx = f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    assert!(!spoken(&fx).join(" ").contains("reset"));
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
}

#[test]
fn reset_done_is_announced_only_after_confirmed_outcome_and_failure_is_spoken() {
    let mut f = fixture();
    let _ = f.run(CoreCmd::ExperienceReset, 1);
    // Pending outcome announces nothing; confirmed complete speaks done.
    let fx = f.reader.handle(
        ReaderMsg::Background(crate::reader::BackgroundMsg::ExperienceReset {
            all: false,
            outcome: crate::experience::ResetOutcome::Complete,
        }),
        f.now,
    );
    assert!(spoken(&fx).join(" ").contains("experience data reset"));
    let fx = f.reader.handle(
        ReaderMsg::Background(crate::reader::BackgroundMsg::ExperienceReset {
            all: true,
            outcome: crate::experience::ResetOutcome::Partial,
        }),
        f.now,
    );
    assert!(spoken(&fx).join(" ").contains("could not be reset"));
    // Report flag off keeps outcome handling silent.
    Arc::make_mut(&mut f.reader.cmd.effective)
        .report
        .experience_reset = false;
    let fx = f.reader.handle(
        ReaderMsg::Background(crate::reader::BackgroundMsg::ExperienceReset {
            all: false,
            outcome: crate::experience::ResetOutcome::Complete,
        }),
        f.now,
    );
    assert!(spoken(&fx).is_empty());
}

#[test]
fn experience_reset_and_maps_say_unavailable_when_folder_flags_allow() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::ExperienceReset, 1);
    assert!(spoken(&fx).join(" ").contains("not enabled"));
    let fx = f.run(CoreCmd::BrowseExperienceMap, 1);
    assert!(spoken(&fx).join(" ").contains("not available"));
    // Report unavailable off: silent but no state change.
    Arc::make_mut(&mut f.reader.cmd.effective)
        .report
        .experience_unavailable = false;
    let fx = f.run(CoreCmd::ExperienceReset, 1);
    assert!(spoken(&fx).is_empty());
    assert_eq!(f.reader.mode().clone(), Mode::Focus);
    // browse.map with map_surface off fails closed without opening a chooser or speaking.
    let fx = f.run(CoreCmd::BrowseMap, 1);
    assert!(spoken(&fx).join(" ").contains("not enabled"));
}

#[test]
fn native_map_fallback_is_explicit_without_web_page_and_respects_report_flag() {
    // A runtime with representation + semantic graph + map_surface on opens the map gate. In a
    // native Focus scope there is no web browse document, so the cold map fallback says the map
    // status instead of the web-only "not in a web page" answer from elements_list.
    let cfg = gorca_config::ExperimentalSettings {
        representation: true,
        semantic_graph: true,
        map_surface: true,
        ..gorca_config::ExperimentalSettings::default()
    };
    let (repr, _rx) = crate::representation::RepresentationRuntime::from_experimental(
        &cfg,
        gorca_graph::GraphKeys::process_keys(),
    );
    assert!(repr.map_surface_enabled());
    let mut f = fixture_with_representation(repr);
    focus_snap(&mut f, 1, Role::Button, StateSet::empty());
    let fx = f.run(CoreCmd::BrowseMap, 1);
    let said = spoken(&fx).join(" ");
    assert!(said.contains("content map is not available"), "{said:?}");
    assert!(!said.contains("not in a web page"), "{said:?}");
    assert!(!said.contains("elements"), "{said:?}");
    assert_eq!(f.reader.mode().clone(), Mode::Focus);

    let cfg_quiet = gorca_config::ExperimentalSettings {
        representation: true,
        semantic_graph: true,
        map_surface: true,
        ..gorca_config::ExperimentalSettings::default()
    };
    let (repr2, _rx2) = crate::representation::RepresentationRuntime::from_experimental(
        &cfg_quiet,
        gorca_graph::GraphKeys::process_keys(),
    );
    let mut quiet = fixture_with_representation(repr2);
    Arc::make_mut(&mut quiet.reader.cmd.effective)
        .report
        .map_fallback = false;
    focus_snap(&mut quiet, 1, Role::Button, StateSet::empty());
    let fx = quiet.run(CoreCmd::BrowseMap, 1);
    assert!(spoken(&fx).is_empty(), "{:?}", spoken(&fx));
}

#[test]
fn suggestions_enter_runs_command_through_chooser_effect_and_records_chooser_event() {
    let (rt, _rx) = ExperienceRuntime::enabled_with_key(true, None, [6; 32]);
    let mut f = fixture();
    f.reader.experience = rt.clone();
    focus_snap(&mut f, 1, Role::Button, StateSet::empty());
    let _ = f.run(CoreCmd::InfoSuggestions, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    let first = f
        .reader
        .chooser
        .as_ref()
        .and_then(|c| c.current_item())
        .cloned()
        .expect("first suggestion");
    let cmd = CoreCmd::ObjectNext;
    assert_eq!(first.label.as_ref(), cmd.spec().help_text());
    let fx = f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    assert!(!matches!(f.reader.mode(), Mode::Chooser { .. }));
    let events = rt.pending_events_snapshot();
    assert_eq!(events.len(), 1, "chooser pick collected one event");
    let ev = &events[0];
    assert_eq!(ev.command, cmd as u16);
    assert_eq!(ev.channel, ChannelCode::Chooser.code());
    assert_eq!(ev.chooser_rank, Some(0));
    assert_eq!(ev.item_class, 1);
    assert_eq!(ev.scope, rt.scope());
    assert_eq!(
        ev.mode,
        ModeCode::Focus.code(),
        "mode when the command was dispatched"
    );
    assert!(
        matches!(f.reader.mode(), Mode::Review { .. }),
        "ObjectNext ran through the chooser effect"
    );
    assert!(!spoken(&fx).iter().any(|s| s.contains("secret text")));
}

#[test]
fn suggestion_source_validates_command_table_and_context() {
    use crate::chooser::ChooserSource;
    use crate::chooser::sources::suggestions::{SuggestionEntry, SuggestionsSource};
    use crate::chooser::types::{ChooserItem, TAG_COMMAND, tagged_key};
    use gorca_config::ContextName;

    let wrong = SuggestionsSource::new(
        ContextName::Focus,
        vec![SuggestionEntry {
            cmd: CoreCmd::BrowseActivate,
            reason: None,
        }],
        false,
        false,
    );
    let item = ChooserItem::new(
        "x",
        tagged_key(TAG_COMMAND, u64::from(CoreCmd::BrowseActivate.id().0)),
    );
    assert!(
        !wrong.validate(&item),
        "browse.activate not allowed in Focus"
    );
    let unknown = ChooserItem::new(
        "x",
        tagged_key(TAG_COMMAND, u64::from(CoreCmd::InfoTimeDate.id().0)),
    );
    assert!(!wrong.validate(&unknown), "command not in candidate list");
    let right = SuggestionsSource::new(
        ContextName::Focus,
        vec![SuggestionEntry {
            cmd: CoreCmd::ObjectNext,
            reason: None,
        }],
        false,
        false,
    );
    assert!(right.validate(&item_for(CoreCmd::ObjectNext)));
}

fn item_for(cmd: CoreCmd) -> crate::chooser::ChooserItem {
    use crate::chooser::types::{ChooserItem, TAG_COMMAND, tagged_key};
    ChooserItem::new(
        cmd.spec().help_text(),
        tagged_key(TAG_COMMAND, u64::from(cmd.id().0)),
    )
}

#[test]
fn flag_off_and_enabled_cold_start_navigation_outputs_are_identical() {
    let mut off = fixture();
    focus_snap(&mut off, 1, Role::Button, StateSet::empty());
    let off_fx = off.run(CoreCmd::ObjectNext, 1);

    let (rt, _rx) = ExperienceRuntime::enabled_with_key(true, None, [7; 32]);
    let mut on = fixture();
    on.reader.experience = rt.clone();
    focus_snap(&mut on, 1, Role::Button, StateSet::empty());
    let on_fx = on.run(CoreCmd::ObjectNext, 1);
    assert_eq!(spoken(&off_fx), spoken(&on_fx), "same reading output");
    assert_eq!(off.reader.mode().clone(), on.reader.mode().clone());
    assert_eq!(rt.counters().events, 1);
}

fn model_policy_for(command: CoreCmd, bias: f32, observations: u64) -> gorca_exp::ModelPolicy {
    use gorca_exp::{DEFAULT_SEED, GruConfig, ModelPolicy, ModelState};
    let config = GruConfig::default();
    let layout = config.layout().expect("layout");
    let bias_offset = layout.offset("C_bias").expect("C_bias");
    let mut state = ModelState::fresh(config, DEFAULT_SEED).expect("model state");
    let slot = usize::from(gorca_exp::slot_of_command(command as u16));
    state.params[bias_offset + slot] = bias;
    state.observations = observations;
    state.adam_step = 1;
    state.b1_pow = gorca_exp::ADAM_BETA1;
    state.b2_pow = gorca_exp::ADAM_BETA2;
    ModelPolicy::from_state(&state).expect("model policy")
}

#[test]
fn model_suggestions_are_learned_when_warm_and_baseline_when_cold_or_off() {
    // Flag-off baseline first item/title.
    let mut off = fixture();
    focus_snap(&mut off, 1, Role::Button, StateSet::empty());
    let _ = off.run(CoreCmd::InfoSuggestions, 1);
    let off_first = off
        .reader
        .chooser
        .as_ref()
        .and_then(|c| c.current_item())
        .map(|i| i.label.to_string());
    let off_title = off
        .reader
        .chooser
        .as_ref()
        .map(|c| c.title().rendered(gorca_i18n::language()).to_string());

    // Cold model (observations = 0): rank returns None and the baseline order is identical.
    let (rt_cold, _rx) = ExperienceRuntime::enabled_with_model(false, true, None, [31; 32]);
    assert_eq!(rt_cold.layer_state_name("experience.model"), "starting");
    rt_cold.test_publish_model(model_policy_for(CoreCmd::ObjectPrev, 5.0, 0));
    let mut cold = fixture();
    cold.reader.experience = rt_cold.clone();
    focus_snap(&mut cold, 1, Role::Button, StateSet::empty());
    let _ = cold.run(CoreCmd::InfoSuggestions, 1);
    let cold_first = cold
        .reader
        .chooser
        .as_ref()
        .and_then(|c| c.current_item())
        .map(|i| i.label.to_string());
    assert_eq!(cold_first, off_first, "cold model falls back to baseline");
    let cold_title = cold
        .reader
        .chooser
        .as_ref()
        .map(|c| c.title().rendered(gorca_i18n::language()).to_string());
    assert_eq!(cold_title, off_title);

    // Warm model: learned candidate wins, adaptive title, explain reason and attribution.
    let (rt, _rx) = ExperienceRuntime::enabled_with_model(false, true, None, [32; 32]);
    rt.test_publish_model(model_policy_for(CoreCmd::ObjectPrev, 15.0, 1_000_000));
    let mut warm = fixture();
    warm.reader.experience = rt.clone();
    focus_snap(&mut warm, 1, Role::Button, StateSet::empty());
    let fx = warm.run(CoreCmd::InfoSuggestions, 1);
    let said = spoken(&fx).join(" ");
    assert!(said.contains("ordered by experience"), "{said:?}");
    let item = warm
        .reader
        .chooser
        .as_ref()
        .and_then(|c| c.current_item())
        .expect("first suggestion");
    assert_eq!(
        item.label.as_ref(),
        CoreCmd::ObjectPrev.spec().help_text(),
        "model bias reorders suggestions"
    );
    assert!(
        item.detail
            .as_deref()
            .is_some_and(|d| d.contains("navigation habits")),
        "learned explain reason: {:?}",
        item.detail
    );
    assert_eq!(rt.counters().predict_queries, 1);
    assert!(!spoken(&fx).iter().any(|s| s.contains("secret text")));

    // Model + heuristics chain: warm model wins over a heuristic store that prefers the baseline.
    let (rt_chain, _rx) = ExperienceRuntime::enabled_with_model(true, true, None, [33; 32]);
    let scope = rt_chain.scope();
    let day = current_day();
    let mut store = HeuristicStore::new(scope, day);
    for _ in 0..80 {
        store
            .apply_event(&event(scope, day, CoreCmd::ObjectNext as u16))
            .expect("heuristic event");
    }
    rt_chain.test_publish_store(store);
    rt_chain.test_publish_model(model_policy_for(CoreCmd::ObjectPrev, 15.0, 1_000_000));
    let mut chain = fixture();
    chain.reader.experience = rt_chain.clone();
    focus_snap(&mut chain, 1, Role::Button, StateSet::empty());
    let _ = chain.run(CoreCmd::InfoSuggestions, 1);
    let chain_first = chain
        .reader
        .chooser
        .as_ref()
        .and_then(|c| c.current_item())
        .map(|i| i.label.to_string());
    assert_eq!(
        chain_first.as_deref(),
        Some(CoreCmd::ObjectPrev.spec().help_text()),
        "model stage ranks before heuristics when warm"
    );

    // Report flag off keeps learned ordering but drops the adaptive announcement suffix.
    let mut quiet = fixture();
    quiet.reader.experience = rt.clone();
    Arc::make_mut(&mut quiet.reader.cmd.effective)
        .report
        .suggestions_adaptive = false;
    focus_snap(&mut quiet, 1, Role::Button, StateSet::empty());
    let _ = quiet.run(CoreCmd::InfoSuggestions, 1);
    let title = quiet
        .reader
        .chooser
        .as_ref()
        .map(|c| c.title().rendered(gorca_i18n::language()).to_string());
    assert_eq!(title.as_deref(), Some("suggestions"));
    let first = quiet
        .reader
        .chooser
        .as_ref()
        .and_then(|c| c.current_item())
        .map(|i| i.label.to_string());
    assert_eq!(
        first.as_deref(),
        Some(CoreCmd::ObjectPrev.spec().help_text())
    );
}

fn browse_hints_fixture() -> (Fx, Arc<crate::hints::PluginHints>) {
    use crate::browse::{Scope, WebMode};
    use crate::mode::{ModeMsg, WebCursor};
    use gorca_doc::web::{DocOp, NodeData, NodeSpec, SubtreeSpec, WebDoc, channel_from};
    use gorca_model::sem::{SemEntry, SemFlags, SemRole, Semantics};
    use gorca_model::{DocId, SrcNodeId};

    let mut f = fixture();
    let public = Arc::new(NodeData {
        src: Some(SrcNodeId(22)),
        ..NodeData::default()
    });
    let secret_sem = Arc::new(SemEntry {
        sem: Semantics {
            role: SemRole::Link,
            flags: SemFlags::SECRET,
            ..Default::default()
        },
        ..Default::default()
    });
    let secret = Arc::new(NodeData {
        src: Some(SrcNodeId(21)),
        sem: Some(secret_sem),
        ..NodeData::default()
    });
    let root = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::DocumentWeb),
        vec![
            SubtreeSpec::leaf(
                NodeSpec::new(SemRole::Link)
                    .name("Public link")
                    .data(public),
            ),
            SubtreeSpec::leaf(
                NodeSpec::new(SemRole::Link)
                    .name("Secret link")
                    .data(secret),
            ),
        ],
    );
    let mut doc = WebDoc::new(11);
    doc.apply(&DocOp::InsertSubtree {
        parent: None,
        before: None,
        subtree: Arc::new(root),
    })
    .expect("doc insert");
    let (_writer, read) = channel_from(doc);
    let docs = Arc::new(crate::DocDirectory::new());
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
    let hints = docs.hints_for(DocId(1));
    f.reader = f
        .reader
        .with_web(Arc::clone(&docs), Arc::new(crate::WebJoin::new()));
    let _ = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::EnterBrowse { doc: DocId(1) }),
        f.now,
    );
    f.reader.web.as_mut().expect("web state").mode = WebMode::Browse {
        doc: DocId(1),
        cur: WebCursor {
            node: gorca_model::DocNodeId::from_parts(0, 0),
            local: 0,
        },
        scope: Scope::Document,
        sticky: false,
    };
    (f, hints)
}

fn browse_suggestion_detail(f: &mut Fx, cmd: CoreCmd) -> Option<String> {
    let label = cmd.spec().help_text();
    for _ in 0..32 {
        if let Some(item) = f.reader.chooser.as_ref().and_then(|c| c.current_item())
            && item.label.as_ref() == label
        {
            return item.detail.as_deref().map(str::to_owned);
        }
        let _ = f.run(CoreCmd::ChooserNext, 1);
    }
    None
}

#[test]
fn suggestion_hints_carry_provenance_and_never_annotate_secret_nodes() {
    use gorca_model::SrcNodeId;

    let hint = |source: &str, hedged: bool| crate::hints::HintEntry {
        group: crate::hints::HintGroup::NavQuicknavHint,
        value: crate::hints::HintValue::Nav(crate::hints::NavHint {
            class_code: 7,
            priority_milli: 500,
            confidence_milli: 950,
        }),
        source: Arc::from(source),
        tier: gorca_model::sem::TrustTier::T2FirstParty,
        p_milli: 850,
        hedged,
    };

    // A secret node's hint must never annotate the suggestion even when its source sorts first.
    let (mut f, hints) = browse_hints_fixture();
    hints.set(SrcNodeId(21), hint("p-secret", false));
    hints.set(SrcNodeId(22), hint("p0", false));
    let _ = f.run(CoreCmd::InfoSuggestions, 1);
    let detail = browse_suggestion_detail(&mut f, CoreCmd::QuicknavNextLink).expect("link item");
    assert_eq!(detail, "suggested by plugin hint from p0");
    assert!(!detail.contains("p-secret"), "{detail:?}");

    // Hedged hints are explicitly marked as unverified.
    let (mut g, hints) = browse_hints_fixture();
    hints.set(SrcNodeId(22), hint("p1", true));
    let _ = g.run(CoreCmd::InfoSuggestions, 1);
    let detail = browse_suggestion_detail(&mut g, CoreCmd::QuicknavNextLink).expect("link item");
    assert_eq!(detail, "suggested by unverified plugin hint from p1");
}

#[test]
fn frozen_model_vocabulary_derives_from_core_command_discriminants() {
    use crate::commands::CoreCmd;
    use gorca_exp::{VOCAB_IDS, command_of_slot, slot_of_command};
    let commands: [(u8, CoreCmd); 47] = [
        (1, CoreCmd::ObjectNext),
        (2, CoreCmd::ObjectPrev),
        (3, CoreCmd::ObjectParent),
        (4, CoreCmd::ObjectFirstChild),
        (5, CoreCmd::ObjectNextInFlow),
        (6, CoreCmd::ObjectPrevInFlow),
        (7, CoreCmd::ReviewNextLine),
        (8, CoreCmd::ReviewPrevLine),
        (9, CoreCmd::ReviewNextWord),
        (10, CoreCmd::ReviewPrevWord),
        (11, CoreCmd::ReviewNextChar),
        (12, CoreCmd::ReviewPrevChar),
        (13, CoreCmd::ReviewTop),
        (14, CoreCmd::ReviewBottom),
        (15, CoreCmd::ReviewNextPage),
        (16, CoreCmd::ReviewPrevPage),
        (17, CoreCmd::BrowseCursorNextLine),
        (18, CoreCmd::BrowseCursorPrevLine),
        (19, CoreCmd::BrowseCursorNextWord),
        (20, CoreCmd::BrowseCursorPrevWord),
        (21, CoreCmd::BrowseCursorPageDown),
        (22, CoreCmd::BrowseCursorPageUp),
        (23, CoreCmd::QuicknavNextHeading),
        (24, CoreCmd::QuicknavPrevHeading),
        (25, CoreCmd::QuicknavNextLink),
        (26, CoreCmd::QuicknavPrevLink),
        (27, CoreCmd::QuicknavNextLandmark),
        (28, CoreCmd::QuicknavPrevLandmark),
        (29, CoreCmd::BrowseContainerStart),
        (30, CoreCmd::BrowseContainerEnd),
        (31, CoreCmd::BrowseActivate),
        (32, CoreCmd::BrowseFind),
        (33, CoreCmd::QuicknavNextList),
        (34, CoreCmd::QuicknavPrevList),
        (35, CoreCmd::QuicknavNextListItem),
        (36, CoreCmd::QuicknavPrevListItem),
        (37, CoreCmd::QuicknavNextCheckbox),
        (38, CoreCmd::QuicknavPrevCheckbox),
        (39, CoreCmd::QuicknavNextGraphic),
        (40, CoreCmd::QuicknavPrevGraphic),
        (41, CoreCmd::QuicknavNextButton),
        (42, CoreCmd::QuicknavPrevButton),
        (43, CoreCmd::QuicknavNextFormField),
        (44, CoreCmd::QuicknavPrevFormField),
        (45, CoreCmd::QuicknavNextEdit),
        (46, CoreCmd::QuicknavPrevEdit),
        (47, CoreCmd::QuicknavNextRadio),
    ];
    assert_eq!(VOCAB_IDS[0], 0);
    for (slot, cmd) in commands {
        let id = cmd as u16;
        assert_eq!(VOCAB_IDS[usize::from(slot)], id, "slot {slot} id");
        assert_eq!(command_of_slot(slot), id);
        assert_eq!(slot_of_command(id), slot);
    }
    // The two caller baseline lists are slots 1..=16 and 17..=32 in frozen order.
    assert_eq!(
        crate::experience::navigation_candidates_for_context(gorca_config::ContextName::Focus),
        VOCAB_IDS[1..17]
    );
    assert_eq!(
        crate::experience::navigation_candidates_for_context(gorca_config::ContextName::Browse),
        VOCAB_IDS[17..33]
    );
}
