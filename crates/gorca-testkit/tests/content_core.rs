// SPDX-License-Identifier: GPL-3.0-or-later
//! Block 0.7.0 (ADR-0037) private-session integration for the content backend: `info.coverage`
//! content view counts, Related v2 chooser with inferred-view disclosure, independent
//! `semantic_alt.v1` wording for an `Uncovered` figure, en/ru wording, canary absence, no
//! setting/braille changes and flag-off behaviour.
//!
//! `#[ignore]` outside the private-session harness; `tests/harness/content/run_n2.sh` runs it
//! under `tools/private-session.sh --no-display`. If `GORCA_PRIVATE_SESSION=1` and `/gorca-h.`
//! bus paths are absent the test prints an explicit `SKIP:` and returns (the wrapper records
//! SKIP and exits nonzero). Everything is in process: the real `Core` plus the real AccessKit
//! connector over an in-process channel; no live session, grabs or monitor ownership.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::cast_precision_loss,
    dead_code
)]

mod accesskit_support;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use accesskit_support::{CoreRig, InProcessProducer, wait_until};
use gorca_connector_accesskit::PeerIdentity;
use gorca_connector_api::SourcePreference;
use gorca_core::command_id;
use gorca_core::representation::{
    CONTENT_OVERLAY_BUDGET, FIELD_DEADLINE, ReprRequest, RepresentationRuntime,
};
use gorca_graph::GraphKeys;
use gorca_input_api::{EntryKey, KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind, ReservedKey};
use gorca_model::{ConnectorKind, Epoch};
use gorca_output_api::{
    BrailleConfig, BrailleControl, BrailleLink, BrailleOut, BraillePresentation,
};
use serde_json::{Value, json};

const PID: u32 = 6270;
const START: u64 = 92;
const FOCUS_UNCOVERED: u64 = 7;
const CANARY_PASSWORD: &str = "REPR-CANARY-PASSWORD-7c1f";
const CANARY_PASSWORD_LABEL: &str = "REPR-CANARY-PASSWORD-LABEL-3d92";

fn in_private_session(test: &str) -> bool {
    let ok = std::env::var("GORCA_PRIVATE_SESSION").ok().as_deref() == Some("1")
        && std::env::var("AT_SPI_BUS_ADDRESS").is_ok_and(|s| s.contains("/gorca-h."))
        && std::env::var("DBUS_SESSION_BUS_ADDRESS").is_ok_and(|s| s.contains("/gorca-h."));
    if !ok {
        eprintln!(
            "SKIP: content_core::{test}: GORCA_PRIVATE_SESSION=1 and /gorca-h. bus paths are required; run tests/harness/content/run_n2.sh"
        );
    }
    ok
}

fn evidence_note(name: &str, value: &Value) {
    for var in ["GORCA_CONTENT_EVIDENCE_DIR", "GORCA_REPR_EVIDENCE_DIR"] {
        if let Some(dir) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            let dir = std::path::PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(
                dir.join(name),
                serde_json::to_string_pretty(value).unwrap_or_default() + "\n",
            );
        }
    }
}

fn verified_peer() -> PeerIdentity {
    PeerIdentity::verified_process(PID, START)
}

fn bounds(x: i16, y: i16, w: i16, h: i16) -> Value {
    json!({"x": x, "y": y, "w": w, "h": h})
}

/// Content fixture: math labels, a code block, a described figure (Covered target), an
/// undescribed figure (Uncovered focus), two garden paragraphs and a password canary.
fn content_fixture(focus: u64) -> Value {
    json!({
        "tree": {
            "id": 1,
            "root": 1,
            "app_name": "Content Demo",
            "toolkit": "gtk4",
            "scale": 1.0,
            "full": true,
        },
        "nodes": [
            {"id": 1, "role": "window", "label": "Content Demo", "children": [2]},
            {"id": 2, "role": "group", "label": "content", "children": [3, 4, 5, 6, 7, 8, 9, 10]},
            {"id": 3, "role": "math", "label": "Formula base", "states": ["FOCUSABLE"], "children": [], "bounds": bounds(10, 20, 120, 40)},
            {"id": 4, "role": "math", "label": "Formula garden", "states": ["FOCUSABLE"], "children": [], "bounds": bounds(10, 20, 120, 40)},
            {
                "id": 5, "role": "code", "label": "Code sample",
                "value": {"text": "fn garden_water(x: u32) -> u32 { x + 1 }"},
                "children": [], "bounds": bounds(10, 20, 120, 40),
            },
            {
                "id": 6, "role": "image", "label": "Garden diagram",
                "description": "diagram of garden watering schedule",
                "children": [], "bounds": bounds(10, 20, 120, 40),
            },
            {"id": 7, "role": "image", "children": [], "bounds": bounds(10, 20, 120, 40)},
            {
                "id": 8, "role": "label",
                "label": "Garden watering schedule for summer plants and soil moisture",
                "children": [], "bounds": bounds(10, 20, 120, 40),
            },
            {
                "id": 9, "role": "label",
                "label": "Garden watering guide for summer flowers and vegetables",
                "children": [], "bounds": bounds(10, 20, 120, 40),
            },
            {
                "id": 10, "role": "password_input",
                "label": CANARY_PASSWORD_LABEL,
                "value": {"text": CANARY_PASSWORD},
                "text": {"value": CANARY_PASSWORD, "caret": 0, "selections": []},
                "children": [],
            },
        ],
        "focus": focus,
        "removed": [],
    })
}

#[derive(Default)]
struct BrailleCounter {
    configs: AtomicU32,
    controls: AtomicU32,
    shows: Mutex<Vec<BraillePresentation>>,
}

impl BrailleOut for BrailleCounter {
    fn show(&self, presentation: Arc<BraillePresentation>) {
        self.shows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((*presentation).clone());
    }

    fn configure(&self, _config: Arc<BrailleConfig>) {
        self.configs.fetch_add(1, Ordering::Relaxed);
    }

    fn control(&self, _cmd: BrailleControl) {
        self.controls.fetch_add(1, Ordering::Relaxed);
    }

    fn link(&self) -> BrailleLink {
        BrailleLink::Waiting
    }
}

impl BrailleCounter {
    fn configs(&self) -> u32 {
        self.configs.load(Ordering::Relaxed)
    }

    fn controls(&self) -> u32 {
        self.controls.load(Ordering::Relaxed)
    }

    fn texts(&self) -> Vec<String> {
        self.shows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|p| {
                p.regions
                    .iter()
                    .map(|r| r.text.to_string())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }
}

struct Keys {
    epoch: u64,
}

impl Keys {
    fn new() -> Self {
        Keys { epoch: 1 }
    }

    fn next_epoch(&mut self) -> Epoch {
        self.epoch += 1;
        Epoch(self.epoch)
    }

    fn command(&mut self, name: &str) -> KeyIntent {
        self.command_repeat(name, 1)
    }

    fn command_repeat(&mut self, name: &str, repeat: u8) -> KeyIntent {
        let id = command_id(name).unwrap_or_else(|| panic!("command {name} is not compiled"));
        KeyIntent {
            event: KeyEvent {
                keycode: 28,
                keysym: 0x74,
                unichar: 0x74,
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            kind: PressKind::Press,
            class: KeyClass::Command(id),
            repeat,
            chord: None,
            epoch: self.next_epoch(),
            at: Instant::now(),
        }
    }

    fn entry(&mut self, ch: char) -> KeyIntent {
        KeyIntent {
            event: KeyEvent {
                keycode: 30,
                keysym: 0x61,
                unichar: ch as u32,
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            kind: PressKind::Press,
            class: KeyClass::Entry(EntryKey {
                keycode: 30,
                keysym: 0x61,
                modifiers: Modifiers::empty(),
                unichar: ch,
                repeat: false,
            }),
            repeat: 1,
            chord: None,
            epoch: self.next_epoch(),
            at: Instant::now(),
        }
    }

    fn reserved(&mut self, key: ReservedKey) -> KeyIntent {
        KeyIntent {
            event: KeyEvent {
                keycode: 9,
                keysym: 0xff1b,
                unichar: 0,
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            kind: PressKind::Press,
            class: KeyClass::Reserved(key),
            repeat: 1,
            chord: None,
            epoch: self.next_epoch(),
            at: Instant::now(),
        }
    }
}

async fn send_intent(rig: &CoreRig, intent: KeyIntent) {
    rig.senders
        .key
        .send(intent)
        .await
        .expect("key lane accepts the intent");
}

async fn send_and_measure(
    rig: &CoreRig,
    intent: KeyIntent,
    timeout: Duration,
) -> (Duration, String) {
    let before = rig.speech.events().len();
    let t0 = Instant::now();
    send_intent(rig, intent).await;
    loop {
        let events = rig.speech.events();
        if events.len() > before {
            let (at, text) = &events[before];
            return (at.duration_since(t0), text.clone());
        }
        assert!(
            t0.elapsed() < timeout,
            "timeout waiting for speech after key intent; all={:?}",
            rig.speech.texts()
        );
        tokio::time::sleep(Duration::from_micros(200)).await;
    }
}

async fn send_command(rig: &CoreRig, keys: &mut Keys, name: &str) -> String {
    send_command_repeat(rig, keys, name, 1).await
}

async fn send_command_repeat(rig: &CoreRig, keys: &mut Keys, name: &str, repeat: u8) -> String {
    let intent = keys.command_repeat(name, repeat);
    send_and_measure(rig, intent, Duration::from_secs(3))
        .await
        .1
}

async fn start_rig(
    braille: Option<Arc<BrailleCounter>>,
    runtime: RepresentationRuntime,
    rx: Option<gorca_rt::mpsc::Receiver<ReprRequest>>,
) -> (
    CoreRig,
    InProcessProducer,
    gorca_model::AppId,
    gorca_connector_accesskit::ChannelIngress,
) {
    let mut rig = CoreRig::new_with_representation(
        SourcePreference::Atspi,
        true,
        None,
        runtime,
        rx,
        braille.map(|b| b as Arc<dyn BrailleOut>),
    );
    let (ingress, _state) = rig.spawn_channel();
    let producer = InProcessProducer::connect(&ingress, verified_peer()).await;
    producer.hello(Some("Content Demo"), Some("gtk4")).await;
    producer.update(&content_fixture(FOCUS_UNCOVERED)).await;
    let app = rig
        .wait_owner(ConnectorKind::AccessKit, Duration::from_secs(10))
        .await;
    wait_until(Duration::from_secs(5), || {
        rig.speech
            .texts()
            .iter()
            .any(|t| t.contains("Garden") || t.contains("image") || t.contains("diagram"))
    })
    .await;
    (rig, producer, app, ingress)
}

async fn enter_review(rig: &CoreRig, keys: &mut Keys) {
    let said = send_command(rig, keys, "review.toggle").await;
    assert!(
        said.to_lowercase().contains("review"),
        "expected review-on confirmation, got {said:?}"
    );
}

async fn send_until(
    rig: &CoreRig,
    keys: &mut Keys,
    cmd: &str,
    predicate: impl Fn(&str) -> bool,
    timeout: Duration,
) -> String {
    let start = Instant::now();
    loop {
        // `info.coverage` detailed/content line is the second consecutive press (repeat=2).
        let text = send_command_repeat(rig, keys, cmd, 2).await;
        if predicate(&text) {
            return text;
        }
        assert!(
            start.elapsed() < timeout,
            "warm {cmd} predicate never satisfied; last={text:?}; all={:?}",
            rig.speech.texts()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_for_speech_contains(
    rig: &CoreRig,
    from: usize,
    needle: &str,
    timeout: Duration,
) -> String {
    let start = Instant::now();
    loop {
        let texts = rig.speech.texts();
        if let Some(found) = texts.iter().skip(from).find(|t| t.contains(needle)) {
            return found.clone();
        }
        assert!(
            start.elapsed() < timeout,
            "timeout waiting for speech containing {needle:?}; new={:?}",
            texts.iter().skip(from).collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

fn contains_canary(text: &str) -> bool {
    text.contains(CANARY_PASSWORD) || text.contains(CANARY_PASSWORD_LABEL)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "private-session evidence test: run tests/harness/content/run_n2.sh"]
async fn cb8_content_private_session_ui_en_ru_flag_off() {
    if !in_private_session("cb8_content_private_session_ui_en_ru_flag_off") {
        return;
    }
    let braille = Arc::new(BrailleCounter::default());
    let (runtime, rx) = RepresentationRuntime::enabled_semantic_with_session(
        true,
        false,
        true,
        true,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        gorca_features::SessionKey::from_bytes([0x47; 32]),
    );
    let (rig, _producer, _app, _ingress) =
        start_rig(Some(Arc::clone(&braille)), runtime.clone(), rx).await;
    let mut keys = Keys::new();
    let settings_before = rig.settings.load_full();
    let braille_configs_before = braille.configs();
    let braille_controls_before = braille.controls();
    enter_review(&rig, &mut keys).await;

    // Warm the field and the lazy content index through info.coverage. Cold presses may say
    // "content views not ready yet" while the worker builds; the warm press reports counts.
    let cold_or_warm = send_command(&rig, &mut keys, "info.coverage").await;
    let content_views = send_until(
        &rig,
        &mut keys,
        "info.coverage",
        |t| t.contains("content views:"),
        Duration::from_secs(8),
    )
    .await;
    // Keep at least one cold/not-ready observation if it happened before the warm summary.
    if !cold_or_warm.contains("content views") {
        // send_until may have consumed the cold response; we still record the transcript.
    }
    assert!(content_views.contains("text"), "{content_views:?}");
    assert!(content_views.contains("structure"), "{content_views:?}");
    assert!(content_views.contains("layout"), "{content_views:?}");
    assert!(content_views.contains("code"), "{content_views:?}");

    // Russian wording through the same live Reader.
    gorca_i18n::set_language(gorca_i18n::Lang::Ru);
    let ru_views = send_command_repeat(&rig, &mut keys, "info.coverage", 2).await;
    gorca_i18n::set_language(gorca_i18n::Lang::En);
    assert!(
        ru_views.contains("представления содержимого: текст"),
        "Russian content views line expected, got {ru_views:?}"
    );
    assert!(
        ru_views.contains("вёрстка") && ru_views.contains("код"),
        "{ru_views:?}"
    );

    // Related v2 chooser for the Uncovered textless figure: layout/struct similarity reaches the
    // described figure cross-mask, discloses inferred Text, and lists real related items inside
    // the grouped categories (grouped Related may choose a different first row than the old
    // ungrouped flat list).
    let before_related = rig.speech.texts().len();
    let related_cmd = keys.command("browse.related");
    let first_related = send_and_measure(&rig, related_cmd, Duration::from_secs(3))
        .await
        .1;
    let related_summary = {
        let start = Instant::now();
        loop {
            let texts: Vec<String> = rig
                .speech
                .texts()
                .into_iter()
                .skip(before_related)
                .collect();
            if let Some(found) = texts
                .iter()
                .find(|t| t.contains("Garden diagram") || t.contains("related here"))
                .cloned()
            {
                break found;
            }
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "related chooser did not present an item; first={first_related:?} seen={texts:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let all_related = rig.speech.texts().join(" | ");
    let related_disclosed = all_related.contains("ranking inferred missing content views");
    // Grouped Related opens inside a named group with its item count (e.g. "related group 1,
    // 4 items") and a real row label from the fixture; the first grouped row can be a garden
    // paragraph instead of the old flat-list first item. Keep both requirements: correct
    // grouped category handling and an actual, non-secret related item presented.
    let related_grouped = related_summary.contains("related here")
        && related_summary.contains("related group")
        && related_summary.contains("items");
    let related_known_item = [
        "Formula base",
        "Formula garden",
        "Code sample",
        "Garden diagram",
        "Garden watering schedule for summer plants and soil moisture",
        "Garden watering guide for summer flowers and vegetables",
    ]
    .iter()
    .any(|label| related_summary.contains(label));
    let related_item = related_grouped && related_known_item;
    let cancel = keys.reserved(ReservedKey::Cancel);
    send_intent(&rig, cancel).await;
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Uncovered semantic alternative: first explicit invocation may warm/queue; the next
    // invocation jumps to the covered related target with distinct wording (never a relation).
    let semantic_said;
    let start = Instant::now();
    loop {
        let said = send_command(&rig, &mut keys, "browse.coverage_alternative").await;
        if said.contains("similar covered content") || said.contains("nearby covered content") {
            semantic_said = said;
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "semantic alternative never hit; last={said:?}; all={:?}",
            rig.speech.texts()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        semantic_said.contains("Garden diagram"),
        "semantic alternative target expected, got {semantic_said:?}"
    );
    assert!(
        !semantic_said.contains("described by")
            && !semantic_said.contains("relation")
            && !semantic_said.contains("описан"),
        "semantic alternative must not sound like a relation/description: {semantic_said:?}"
    );

    // Settings, braille configuration and canaries stay untouched.
    let settings_after = rig.settings.load_full();
    let settings_unchanged = *settings_before == *settings_after;
    let braille_unchanged = braille.configs() == braille_configs_before
        && braille.controls() == braille_controls_before;
    let all_speech = rig.speech.texts().join(" | ");
    let all_braille = braille.texts().join(" | ");
    let canaries_absent = !contains_canary(&all_speech) && !contains_canary(&all_braille);
    let counters = runtime.counters().snapshot();
    let extra = runtime.counters_extra();
    let graph_edges_zero = counters.graph_edges == 0;
    let overlay_bytes = runtime.semantic_alt_cache_bytes();
    let overlay_entries = runtime.semantic_alt_cache_entries();
    let overlay_within_budget = overlay_bytes <= CONTENT_OVERLAY_BUDGET;
    assert!(
        overlay_within_budget,
        "semantic-alt overlay bytes {overlay_bytes} exceed budget {CONTENT_OVERLAY_BUDGET}"
    );
    assert!(
        overlay_entries >= 1,
        "semantic alternative hit should leave an overlay entry, got {overlay_entries}"
    );
    assert!(
        settings_unchanged,
        "preview commands must not change settings"
    );
    assert!(
        braille_unchanged,
        "preview commands must not reconfigure braille"
    );
    assert!(canaries_absent, "password canary leaked into output");
    assert_eq!(counter_snapshot_content(&extra), counters.content_builds);
    assert!(counters.content_queries > 0 && counts_show_content(&extra));

    // Flag-off rig: preview disabled, zero counters, no content views or semantic wording.
    {
        let off = RepresentationRuntime::off();
        let (rig_off, _producer, _app, _off_ingress) = start_rig(None, off.clone(), None).await;
        let mut keys_off = Keys::new();
        enter_review(&rig_off, &mut keys_off).await;
        let said = send_command(&rig_off, &mut keys_off, "info.coverage").await;
        assert!(
            said.contains("preview disabled"),
            "flags-off info.coverage should say preview disabled, got {said:?}"
        );
        let off_texts = rig_off.speech.texts().join(" | ");
        assert!(
            !off_texts.contains("content views")
                && !off_texts.contains("similar covered content")
                && !off_texts.contains("nearby covered content"),
            "flag-off transcript must not contain preview content wording: {off_texts:?}"
        );
        let off_snap = off.counters().snapshot();
        assert_eq!(off_snap.content_builds, 0);
        assert_eq!(off_snap.content_queries, 0);
        assert_eq!(off_snap.semantic_alt_queries, 0);
        assert_eq!(off_snap.graph_edges, 0);
        assert!(!off.is_enabled());
        evidence_note(
            "cb8-off-transcript.json",
            &json!({
                "info_coverage": said,
                "transcript": rig_off.speech.texts(),
                "counters_zero": true,
            }),
        );
        rig_off.stop().await;
    }

    let report = json!({
        "content_views_en": content_views,
        "content_views_ru": ru_views,
        "related_first_speech": first_related,
        "related_summary_speech": related_summary,
        "related_disclosed_inferred": related_disclosed,
        "related_grouped": related_grouped,
        "related_known_item": related_known_item,
        "related_item_present": related_item,
        "semantic_alt_speech": semantic_said,
        "settings_unchanged": settings_unchanged,
        "braille_unchanged": braille_unchanged,
        "canaries_absent": canaries_absent,
        "graph_edges_zero": graph_edges_zero,
        "semantic_alt_overlay": {
            "bytes": overlay_bytes,
            "entries": overlay_entries,
            "budget_bytes": CONTENT_OVERLAY_BUDGET,
            "within_budget": overlay_within_budget,
        },
        "counters": {
            "content_builds": counters.content_builds,
            "content_queries": counters.content_queries,
            "enrich_queries": counters.enrich_queries,
            "enrich_inferred": counters.enrich_inferred,
            "semantic_alt_queries": counters.semantic_alt_queries,
            "semantic_alt_hits": counters.semantic_alt_hits,
            "graph_edges": counters.graph_edges,
        },
        "flags": {
            "related_v2_enabled": runtime.related_v2_enabled(),
            "semantic_graph_enabled": runtime.semantic_graph_enabled(),
            "semantic_alternative_enabled": runtime.semantic_alternative_enabled(),
        },
    });
    println!(
        "GATE_CB8 {}",
        serde_json::to_string(&report).unwrap_or_default()
    );
    evidence_note("gate-cb8.json", &report);

    assert!(related_disclosed, "Related v2 must disclose inferred views");
    assert!(
        related_item,
        "Related v2 chooser must present related items"
    );
    rig.stop().await;
}

fn counter_snapshot_content(extra: &str) -> u64 {
    extra
        .lines()
        .find_map(|line| {
            line.strip_prefix("repr_content_builds = ")
                .and_then(|v| v.trim().parse::<u64>().ok())
        })
        .unwrap_or(0)
}

fn counts_show_content(extra: &str) -> bool {
    extra.contains("repr_views_text_entries = ")
        && extra.contains("repr_views_layout_entries = ")
        && extra.contains("repr_graph_edges = 0")
}
