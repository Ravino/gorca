// SPDX-License-Identifier: GPL-3.0-or-later
//! Block 0.6.0 (ADR-0036) private-session integration for the experimental representation
//! preview: R-5 chooser/command latency and R-10 chooser/JumpTo/filter/paging/speech/braille,
//! no setting changes and flag-off behaviour.
//!
//! The tests are `#[ignore]` outside the private-session harness (a documented marker in normal
//! `cargo test`, never a silent pass). `tests/harness/representation/run_n2.sh` runs them under
//! `tools/private-session.sh --no-display`; if `GORCA_PRIVATE_SESSION=1` and `/gorca-h.` bus
//! paths are absent a test prints an explicit `SKIP:` line (the wrapper records SKIP and exits
//! nonzero). Everything is in process: the real `Core` plus the real AccessKit connector over an
//! in-process channel, no live session, no grabs, no keyboard-monitor ownership.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::cast_precision_loss
)]

mod accesskit_support;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use accesskit_support::{CoreRig, InProcessProducer, wait_until};
use gorca_connector_accesskit::PeerIdentity;
use gorca_connector_api::SourcePreference;
use gorca_core::command_id;
use gorca_core::representation::{FIELD_DEADLINE, ReprRequest, RepresentationRuntime};
use gorca_graph::GraphKeys;
use gorca_input_api::{EntryKey, KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind, ReservedKey};
use gorca_model::{ConnectorKind, Epoch};
use gorca_output_api::{
    BrailleConfig, BrailleControl, BrailleLink, BrailleOut, BraillePresentation, ReadyInfo,
};
use serde_json::{Value, json};

const PID: u32 = 6260;
const START: u64 = 91;
const FOCUS_MATH: u64 = 3;
const COVERED_LABELS: usize = 70;
const CANARY_PASSWORD: &str = "REPR-CANARY-PASSWORD-7c1f";
const CANARY_PASSWORD_LABEL: &str = "REPR-CANARY-PASSWORD-LABEL-3d92";

fn in_private_session(test: &str) -> bool {
    let ok = std::env::var("GORCA_PRIVATE_SESSION").ok().as_deref() == Some("1")
        && std::env::var("AT_SPI_BUS_ADDRESS").is_ok_and(|s| s.contains("/gorca-h."))
        && std::env::var("DBUS_SESSION_BUS_ADDRESS").is_ok_and(|s| s.contains("/gorca-h."));
    if !ok {
        eprintln!(
            "SKIP: representation_core::{test}: GORCA_PRIVATE_SESSION=1 and /gorca-h. bus paths are required; run tests/harness/representation/run_n2.sh"
        );
    }
    ok
}

fn evidence_note(name: &str, value: &Value) {
    if let Some(dir) = std::env::var_os("GORCA_REPR_EVIDENCE_DIR").filter(|v| !v.is_empty()) {
        let dir = std::path::PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(
            dir.join(name),
            serde_json::to_string_pretty(value).unwrap_or_default() + "\n",
        );
    }
}

fn verified_peer() -> PeerIdentity {
    PeerIdentity::verified_process(PID, START)
}

/// A scope fixture with every status the preview chooser can show:
/// `Formula base`/`Formula garden`/`Formula schedule` are math (Partial under speech-only),
/// an unnamed image is Uncovered, 70 labels are Covered, and a password node carries canaries.
fn coverage_fixture(focus: u64) -> Value {
    let mut panel_children = vec![3u64, 4, 5, 6];
    let mut nodes = vec![
        json!({"id": 1, "role": "window", "label": "Coverage Demo", "children": [2]}),
        json!({"id": 2, "role": "group", "label": "content", "children": panel_children.clone()}),
        json!({"id": 3, "role": "math", "label": "Formula base", "states": ["FOCUSABLE"], "children": []}),
        json!({"id": 4, "role": "math", "label": "Formula garden", "states": ["FOCUSABLE"], "children": []}),
        json!({"id": 5, "role": "math", "label": "Formula schedule", "states": ["FOCUSABLE"], "children": []}),
        json!({"id": 6, "role": "image", "children": []}),
        json!({
            "id": 7, "role": "password_input",
            "label": CANARY_PASSWORD_LABEL,
            "value": {"text": CANARY_PASSWORD},
            "text": {"value": CANARY_PASSWORD, "caret": 0, "selections": []},
            "children": [],
        }),
    ];
    let base = 10u64;
    for i in 0..COVERED_LABELS {
        let id = base + i as u64;
        panel_children.push(id);
        nodes.push(json!({
            "id": id, "role": "label",
            "label": format!("Garden item {:02}", i + 1),
            "children": [],
        }));
    }
    nodes[1] = json!({"id": 2, "role": "group", "label": "content", "children": panel_children});
    json!({
        "tree": {
            "id": 1,
            "root": 1,
            "app_name": "Coverage Demo",
            "toolkit": "gtk4",
            "scale": 1.0,
            "full": true,
        },
        "nodes": nodes,
        "focus": focus,
        "removed": [],
    })
}

#[derive(Debug, Default)]
struct RecordingBraille {
    link: Mutex<Option<BrailleLink>>,
    shows: Mutex<Vec<BraillePresentation>>,
    configs: Mutex<Vec<BrailleConfig>>,
    controls: Mutex<u32>,
}

impl RecordingBraille {
    fn new(ready: bool) -> Arc<Self> {
        let out = Arc::new(Self::default());
        out.set_ready(ready);
        out
    }

    fn set_ready(&self, ready: bool) {
        let link = if ready {
            BrailleLink::Ready(Arc::new(ReadyInfo::new(40, 1, 8, "vr", "Virtual")))
        } else {
            BrailleLink::Waiting
        };
        *self.link.lock().unwrap_or_else(PoisonError::into_inner) = Some(link);
    }

    fn shows(&self) -> Vec<BraillePresentation> {
        self.shows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn texts(&self) -> Vec<String> {
        self.shows()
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

    fn config_count(&self) -> usize {
        self.configs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    fn control_count(&self) -> u32 {
        *self.controls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl BrailleOut for RecordingBraille {
    fn show(&self, presentation: Arc<BraillePresentation>) {
        self.shows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((*presentation).clone());
    }

    fn configure(&self, config: Arc<BrailleConfig>) {
        self.configs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((*config).clone());
    }

    fn control(&self, _cmd: BrailleControl) {
        *self.controls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
    }

    fn link(&self) -> BrailleLink {
        self.link
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or(BrailleLink::Waiting)
    }
}

/// A command or reserved key sender with a monotonic utterance epoch.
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
            repeat: 1,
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

/// Send one intent and wait for the next new speech event; returns its measured latency
/// (`RecordingSpeech` stamps at `submit`, so polling only affects detection delay) and text.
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
    let intent = keys.command(name);
    send_and_measure(rig, intent, Duration::from_secs(3))
        .await
        .1
}

async fn start_rig(
    braille: Option<Arc<RecordingBraille>>,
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
    producer.hello(Some("Coverage Demo"), Some("gtk4")).await;
    producer.update(&coverage_fixture(FOCUS_MATH)).await;
    let app = rig
        .wait_owner(ConnectorKind::AccessKit, Duration::from_secs(10))
        .await;
    wait_until(Duration::from_secs(5), || {
        rig.speech
            .texts()
            .iter()
            .any(|t| t.contains("Formula base"))
    })
    .await;
    (rig, producer, app, ingress)
}

/// Warm the surface field through the real worker and wait until its first summary is ready.
async fn warm_field(rig: &CoreRig, runtime: &RepresentationRuntime, keys: &mut Keys) -> String {
    let first = send_command(rig, keys, "info.coverage").await;
    if first.contains("nodes") && first.contains("covered") {
        return first;
    }
    let start = Instant::now();
    loop {
        let counts = runtime.counters().snapshot();
        if counts.field_nodes > 0 || counts.field_failures > 0 {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "field build never completed; speech={:?} counts={counts:?}",
            rig.speech.texts()
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    tokio::time::sleep(Duration::from_millis(5)).await;
    let text = send_command(rig, keys, "info.coverage").await;
    assert!(
        text.contains("nodes") && text.contains("covered"),
        "warm info.coverage summary expected, got {text:?}; all={:?}",
        rig.speech.texts()
    );
    text
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn percentile(samples_ms: &[f64], p: f64) -> f64 {
    assert!(!samples_ms.is_empty());
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = (p * sorted.len() as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

fn summary(samples_ms: &[f64]) -> Value {
    json!({
        "n": samples_ms.len(),
        "p50_ms": percentile(samples_ms, 0.50),
        "p95_ms": percentile(samples_ms, 0.95),
        "p99_ms": percentile(samples_ms, 0.99),
        "max_ms": samples_ms.iter().copied().fold(0.0f64, f64::max),
    })
}

async fn enter_review(rig: &CoreRig, keys: &mut Keys) {
    let said = send_command(rig, keys, "review.toggle").await;
    assert!(
        said.to_lowercase().contains("review"),
        "expected review-on confirmation, got {said:?}"
    );
}

async fn reset_to_focus_in_review(rig: &CoreRig, keys: &mut Keys) {
    let said = send_command(rig, keys, "review.to_focus").await;
    assert!(
        said.contains("Formula base"),
        "review.to_focus should speak the focused node, got {said:?}"
    );
    enter_review(rig, keys).await;
}

/// Send `cmd` until it answers with a warm summary (cold requests queue one build and say
/// "coverage not ready yet"); polling does not affect any measured sample.
async fn wait_summary_command(rig: &CoreRig, keys: &mut Keys, cmd: &str) -> String {
    let start = Instant::now();
    loop {
        let text = send_command(rig, keys, cmd).await;
        if text.contains("nodes") && text.contains("covered") {
            return text;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "warm {cmd} summary never arrived; last={text:?} all={:?}",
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
#[ignore = "private-session evidence test: run tests/harness/representation/run_n2.sh"]
async fn r5_chooser_command_latency() {
    if !in_private_session("r5_chooser_command_latency") {
        return;
    }
    let braille = RecordingBraille::new(false);
    let (runtime, rx) =
        RepresentationRuntime::enabled(true, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let (rig, _producer, _app, _ingress) =
        start_rig(Some(Arc::clone(&braille)), runtime.clone(), rx).await;
    let mut keys = Keys::new();
    enter_review(&rig, &mut keys).await;
    let first_summary = warm_field(&rig, &runtime, &mut keys).await;
    assert!(
        first_summary.contains("partial"),
        "summary: {first_summary:?}"
    );

    // Warm info.coverage (>= 40 samples).
    let mut info = Vec::new();
    for _ in 0..50 {
        let intent = keys.command("info.coverage");
        let (dt, text) = send_and_measure(&rig, intent, Duration::from_secs(2)).await;
        assert!(
            text.contains("nodes") && text.contains("covered"),
            "warm info.coverage should hit the cache, got {text:?}"
        );
        info.push(dt.as_secs_f64() * 1000.0);
    }

    // Warm browse.coverage_alternative: a successful JumpTo moves the cursor, so return to the
    // focused partial node through a fresh review entry before every sample.
    let mut alternative = Vec::new();
    let mut alt_speech = Vec::new();
    for i in 0..30 {
        if i > 0 {
            reset_to_focus_in_review(&rig, &mut keys).await;
        }
        let intent = keys.command("browse.coverage_alternative");
        let (dt, text) = send_and_measure(&rig, intent, Duration::from_secs(2)).await;
        assert!(
            text.to_lowercase().contains("alternative") || text.contains("Garden item"),
            "expected the nearest covered alternative speech, got {text:?}"
        );
        alt_speech.push(text);
        alternative.push(dt.as_secs_f64() * 1000.0);
    }

    // Warm chooser open -> first page; cancel closes without speech.
    let mut chooser_open = Vec::new();
    let mut first_open_speech = String::new();
    for _ in 0..50 {
        let open = keys.command("browse.coverage_list");
        let (dt, text) = send_and_measure(&rig, open, Duration::from_secs(2)).await;
        assert!(
            text.contains("scope coverage")
                || text.contains("Uncovered")
                || text.contains("Covered"),
            "chooser should open with title/category/item, got {text:?}"
        );
        if first_open_speech.is_empty() {
            first_open_speech = text.clone();
        }
        chooser_open.push(dt.as_secs_f64() * 1000.0);
        let cancel = keys.reserved(ReservedKey::Cancel);
        send_intent(&rig, cancel).await;
        // Ensure the close is processed before the next open (the key lane is ordered).
        tokio::task::yield_now().await;
    }

    // Cold chooser page: clear the field cache and measure send -> first speech after the worker
    // answer. Must resolve or fail within the 250 ms deadline + 5 ms grace.
    runtime.clear();
    let open = keys.command("browse.coverage_list");
    let (cold_dt, cold_text) = send_and_measure(&rig, open, Duration::from_secs(2)).await;
    assert!(
        cold_text.contains("scope coverage")
            || cold_text.contains("Uncovered")
            || cold_text.contains("Partial")
            || cold_text.contains("Covered")
            || cold_text.contains("unavailable"),
        "cold chooser should resolve or fail with a boundary, got {cold_text:?}"
    );
    let cold_ms = cold_dt.as_secs_f64() * 1000.0;
    let cancel = keys.reserved(ReservedKey::Cancel);
    send_intent(&rig, cancel).await;

    let info_p99 = percentile(&info, 0.99);
    let alt_p99 = percentile(&alternative, 0.99);
    let open_p99 = percentile(&chooser_open, 0.99);
    let report = json!({
        "info_coverage": summary(&info),
        "coverage_alternative": summary(&alternative),
        "coverage_list_open": summary(&chooser_open),
        "info_coverage_p99_ms": info_p99,
        "coverage_alternative_p99_ms": alt_p99,
        "coverage_list_open_p99_ms": open_p99,
        "cold_chooser_deadline_ms": cold_ms,
        "cold_chooser_speech": cold_text,
        "first_open_speech": first_open_speech,
        "alternative_speech_sample": alt_speech.first(),
        "braille_ready": braille.link().is_ready(),
        "sleep_note": "latency is measured from key send to RecordingSpeech::submit timestamp; polling detects the event",
    });
    println!(
        "GATE_R5 {}",
        serde_json::to_string(&report).unwrap_or_default()
    );
    evidence_note("gate-r5.json", &report);

    assert!(
        info_p99 <= 5.0,
        "warm info.coverage p99 {info_p99:.3} ms > 5 ms"
    );
    assert!(
        alt_p99 <= 5.0,
        "warm browse.coverage_alternative p99 {alt_p99:.3} ms > 5 ms"
    );
    assert!(
        open_p99 <= 15.0,
        "warm browse.coverage_list open p99 {open_p99:.3} ms > 15 ms"
    );
    assert!(
        cold_ms <= 255.0,
        "cold chooser page {cold_ms:.3} ms > 250 ms deadline + 5 ms"
    );

    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "private-session evidence test: run tests/harness/representation/run_n2.sh"]
async fn r10_private_session_chooser_filter_paging_jumpto_speech_braille_flag_off() {
    if !in_private_session(
        "r10_private_session_chooser_filter_paging_jumpto_speech_braille_flag_off",
    ) {
        return;
    }
    let braille = RecordingBraille::new(false);
    let (runtime, rx) =
        RepresentationRuntime::enabled(true, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let (rig, _producer, _app, _ingress) =
        start_rig(Some(Arc::clone(&braille)), runtime.clone(), rx).await;
    let mut keys = Keys::new();
    let settings_before = rig.settings.load_full();
    enter_review(&rig, &mut keys).await;
    let summary_text = warm_field(&rig, &runtime, &mut keys).await;
    assert!(summary_text.contains("nodes"), "summary: {summary_text:?}");

    // Open the coverage chooser on the warm scope. Categories are Uncovered, Partial, Covered;
    // empty categories are omitted.
    let open = keys.command("browse.coverage_list");
    let open_text = send_and_measure(&rig, open, Duration::from_secs(3)).await.1;
    assert!(
        open_text.contains("scope coverage") || open_text.contains("Uncovered"),
        "coverage chooser title expected, got {open_text:?}"
    );

    // Next category: Partial. The item labels resolve from the live mirror.
    let partial_text = send_command(&rig, &mut keys, "chooser.category_next").await;
    assert!(
        partial_text.contains("Partial")
            || partial_text.contains("Formula base")
            || partial_text.contains("Formula garden"),
        "partial category expected after category_next, got {partial_text:?}"
    );

    // Type-to-filter inside Partial: "garden" matches only Formula garden.
    let entry_count = rig.speech.texts().len();
    for ch in "garden".chars() {
        let intent = keys.entry(ch);
        send_intent(&rig, intent).await;
        tokio::task::yield_now().await;
    }
    let filter_speech =
        wait_for_speech_contains(&rig, entry_count, "Formula garden", Duration::from_secs(2)).await;
    assert!(
        !filter_speech.contains("Formula schedule"),
        "filter should not present the non-matching item: {filter_speech:?}"
    );

    // Enter activates the item: chooser closes and the cursor jumps to Formula garden with the
    // normal destination wording.
    let before_enter = rig.speech.texts().len();
    let accept = keys.reserved(ReservedKey::Accept);
    send_intent(&rig, accept).await;
    let jump_text =
        wait_for_speech_contains(&rig, before_enter, "Formula garden", Duration::from_secs(3))
            .await;
    assert!(
        jump_text.to_lowercase().contains("math") || jump_text.contains("Formula garden"),
        "destination should be spoken normally, got {jump_text:?}"
    );
    // The chooser is closed: the next coverage command answers with the summary, not a list.
    let after_jump_summary = send_command(&rig, &mut keys, "info.coverage").await;
    assert!(
        after_jump_summary.contains("nodes") && after_jump_summary.contains("covered"),
        "expected review-mode summary after Enter closed the chooser, got {after_jump_summary:?}"
    );

    // Paging over the long Covered category: PageDown moves off item 1 to a later page/item.
    let reopen = keys.command("browse.coverage_list");
    let reopen_text = send_and_measure(&rig, reopen, Duration::from_secs(3))
        .await
        .1;
    assert!(
        reopen_text.contains("scope coverage") || reopen_text.contains("Uncovered"),
        "reopened chooser title expected, got {reopen_text:?}"
    );
    let partial_again = send_command(&rig, &mut keys, "chooser.category_next").await;
    assert!(
        partial_again.contains("Partial") || partial_again.contains("Formula"),
        "second category expected to be Partial, got {partial_again:?}"
    );
    let category_speech = send_command(&rig, &mut keys, "chooser.category_next").await;
    assert!(
        category_speech.contains("Covered") || category_speech.contains("Garden item"),
        "third category expected to be Covered, got {category_speech:?}"
    );
    let first_item_speech = category_speech.clone();
    let page_text = send_command(&rig, &mut keys, "chooser.page_down").await;
    assert!(
        page_text != first_item_speech && page_text.contains("Garden item"),
        "page_down should announce a later covered item; first={first_item_speech:?} page={page_text:?}"
    );
    let cancel = keys.reserved(ReservedKey::Cancel);
    send_intent(&rig, cancel).await;
    tokio::task::yield_now().await;

    // Braille ready: availability changes to speech+braille; warm the new field key, then the
    // coverage summary and chooser must reach braille through the existing PresIr renderer.
    let configs_before = braille.config_count();
    let controls_before = braille.control_count();
    braille.set_ready(true);
    let first_braille_text = send_command(&rig, &mut keys, "info.coverage").await;
    if !(first_braille_text.contains("nodes") && first_braille_text.contains("covered")) {
        let braille_summary = wait_summary_command(&rig, &mut keys, "info.coverage").await;
        assert!(
            braille_summary.contains("nodes") && braille_summary.contains("covered"),
            "braille-mode summary expected, got {braille_summary:?}"
        );
    }
    wait_until(Duration::from_secs(2), || {
        braille
            .texts()
            .iter()
            .any(|t| t.contains("nodes") && (t.contains("covered") || t.contains("partial")))
    })
    .await;
    let braille_texts = braille.texts();
    let braille_summary_found = braille_texts
        .iter()
        .any(|t| t.contains("nodes") && (t.contains("covered") || t.contains("partial")));
    assert!(
        braille_summary_found,
        "coverage summary should reach braille; shows={braille_texts:?}"
    );

    // Braille chooser open.
    let shows_before_open = braille.shows().len();
    let open = keys.command("browse.coverage_list");
    let braille_open_speech = send_and_measure(&rig, open, Duration::from_secs(3)).await.1;
    let start = Instant::now();
    loop {
        let texts: Vec<String> = braille
            .texts()
            .into_iter()
            .skip(shows_before_open)
            .collect();
        if texts.iter().any(|t| {
            t.contains("scope coverage") || t.contains("Uncovered") || t.contains("Garden item")
        }) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "chooser presentation did not reach braille; speech={braille_open_speech:?} shows={texts:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let cancel = keys.reserved(ReservedKey::Cancel);
    send_intent(&rig, cancel).await;
    tokio::task::yield_now().await;
    assert_eq!(
        braille.config_count(),
        configs_before,
        "preview commands must not reconfigure braille"
    );
    assert_eq!(
        braille.control_count(),
        controls_before,
        "preview commands must not send braille control commands"
    );

    // No settings changed, no canary in speech or braille, no preview speech without a command.
    let settings_after = rig.settings.load_full();
    assert_eq!(
        *settings_before, *settings_after,
        "preview commands must not change settings"
    );
    let all_speech = rig.speech.texts().join(" | ");
    let all_braille = braille.texts().join(" | ");
    assert!(
        !contains_canary(&all_speech),
        "password canary leaked into speech"
    );
    assert!(
        !contains_canary(&all_braille),
        "password canary leaked into braille"
    );

    // Braille-ready coverage command transcript sample.
    evidence_note(
        "r10-transcript.json",
        &json!({
            "open_speech": open_text,
            "partial_speech": partial_text,
            "filter_speech": filter_speech,
            "jump_speech": &jump_text,
            "after_jump_summary": after_jump_summary,
            "reopen_speech": reopen_text,
            "category_speech": category_speech,
            "page_speech": page_text,
            "braille_open_speech": braille_open_speech,
            "braille_texts_tail": braille_texts.iter().rev().take(6).collect::<Vec<_>>(),
            "settings_unchanged": true,
            "braille_configs_unchanged": true,
            "canaries_absent": true,
        }),
    );

    // Flag-off rig: preview commands are disabled, no field/worker activity, normal focus speech
    // unaffected.
    {
        let off = RepresentationRuntime::off();
        let (rig_off, _producer, _app, _off_ingress) = start_rig(None, off.clone(), None).await;
        let mut keys_off = Keys::new();
        let focus_texts = rig_off.speech.texts();
        assert!(
            focus_texts.iter().any(|t| t.contains("Formula base")),
            "normal focus speech expected with flags off: {focus_texts:?}"
        );
        assert!(
            !focus_texts
                .iter()
                .any(|t| t.contains("coverage") || t.contains("preview")),
            "no preview speech without an explicit command: {focus_texts:?}"
        );
        enter_review(&rig_off, &mut keys_off).await;
        let said = send_command(&rig_off, &mut keys_off, "info.coverage").await;
        assert!(
            said.contains("preview disabled"),
            "flags-off info.coverage should say preview disabled, got {said:?}"
        );
        let snap = off.counters().snapshot();
        assert_eq!(snap.field_builds, 0);
        assert_eq!(snap.field_hits, 0);
        assert_eq!(snap.field_misses, 0);
        assert_eq!(snap.field_nodes, 0);
        assert_eq!(snap.related_builds, 0);
        assert!(!off.is_enabled());
        rig_off.stop().await;
    }

    let report = json!({
        "categories": ["Uncovered", "Partial", "Covered"],
        "filter_matched": "Formula garden",
        "page_down_advanced": true,
        "jump_speech": &jump_text,
        "braille_summary_delivered": braille_summary_found,
        "braille_chooser_delivered": true,
        "settings_unchanged": true,
        "braille_reconfigured": false,
        "canaries_absent": true,
        "flag_off_preview_disabled": true,
        "flag_off_counters_zero": true,
        "cold_reader_preview_commands": [
            "info.coverage",
            "browse.coverage_list",
            "browse.coverage_alternative"
        ],
    });
    println!(
        "GATE_R10 {}",
        serde_json::to_string(&report).unwrap_or_default()
    );
    evidence_note("gate-r10.json", &report);

    rig.stop().await;
}
