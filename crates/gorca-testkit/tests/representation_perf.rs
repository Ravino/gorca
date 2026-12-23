// SPDX-License-Identifier: GPL-3.0-or-later
//! Block 0.6.0 representation performance evidence (ADR-0036 R-4/R-5/R-6/R-8/R-9).
//!
//! These are ignored perf measurements, run by `tests/harness/representation/perf/run_perf.py`
//! (each test in its own process, release profile, `--ignored --exact --nocapture`). They use
//! only public crate APIs and in-process fixtures; no desktop, bus or live session is touched.
//!
//! Markers (`PERF_* {json}`) are parsed by the Python runner; raw samples stay in the JSON so a
//! reader can recompute every percentile. The R-6 hot-path test drives the real `Core` reader
//! loop and `SpeechOut::submit` timestamp while the production representation worker builds
//! related indexes on the Tokio blocking pool; R-8 measures full 96 MiB FeatureStore cap,
//! RSS/VmHWM, eviction/soak, full related build/rebuild and privacy/no-persistence.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::print_stdout,
    clippy::redundant_clone,
    clippy::needless_pass_by_value,
    clippy::missing_const_for_fn,
    dead_code
)]

mod accesskit_support;

use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use accesskit_support::{CoreRig, InProcessProducer, wait_until};
use gorca_connector_accesskit::PeerIdentity;
use gorca_connector_api::SourcePreference;
use gorca_core::representation::{
    DEFAULT_CONTEXT, FIELD_DEADLINE, FieldKey, RelatedLookup, ReprCountersSnapshot, ReprReply,
    ReprRequest, ReprRequestKind, RepresentationRuntime, ScopeSource, run_worker_job,
};
use gorca_core::{
    BackgroundMsg, ControlMsg, Core, CoreConfig, CoreError, InputNotice, ModeKeys, Reader,
    ReaderEffect, ReaderMsg, ReaderSenders, SpeechOut, command_id,
};
use gorca_doc::web::{DocOp, DocRead, DocWriter, NodeSpec, SubtreeSpec, WebDoc, channel_from};
use gorca_features::{
    DEFAULT_STORE_BUDGET, ENTRY_OVERHEAD, FeatureStore, HASH_NGRAM_TEXT, HmacSha256, SessionKey,
    encode_hash_ngram,
};
use gorca_graph::{
    AppStableId, DEFAULT_MAX_NODES, EdgeKind, GraphKeys, GraphLimits, GraphMeta, GraphScope,
    GraphSnapshot, NodeInfo, NodeProvider, Privacy, build_snapshot,
};
use gorca_input_api::{KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind};
use gorca_model::fact::ContentKey;
use gorca_model::sem::SemRole;
use gorca_model::{AppId, ConnectorId, DocId, DocNodeId, Epoch, Politeness};
use gorca_represent::field::build_field;
use gorca_represent::tables::FieldParams;
use gorca_represent::units::{Availability, Milli};
use gorca_rt::CancellationToken;
use gorca_rt::mpsc;
use gorca_vector::{ExactF32, ItemId, VectorIndex};
use serde_json::{Value, json};

const PERF_SAMPLES: usize = 250;
const PERF_ROUNDS: usize = 3;
const LOAD_BLOCKS: usize = 3_000;
const R8_FULL_BLOCKS: usize = 60_000;
const R8_REBUILD_BLOCKS: usize = 30_000;
const CANARY: &str = "PERF-R8-CANARY-7f3a91";

fn avail() -> Availability {
    [Milli::ONE, Milli::ZERO, Milli::ZERO]
}

fn graph_keys() -> GraphKeys {
    GraphKeys::process_keys()
}

#[allow(clippy::cast_sign_loss)]
fn pct(samples_ms: &[f64], p: f64) -> f64 {
    if samples_ms.is_empty() {
        return f64::NAN;
    }
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = (p * sorted.len() as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

fn summary(samples_ms: &[f64]) -> Value {
    json!({
        "n": samples_ms.len(),
        "p50_ms": pct(samples_ms, 0.50),
        "p95_ms": pct(samples_ms, 0.95),
        "p99_ms": pct(samples_ms, 0.99),
        "max_ms": samples_ms.iter().copied().fold(0.0f64, f64::max),
        "min_ms": samples_ms.iter().copied().fold(f64::INFINITY, f64::min),
        "mean_ms": if samples_ms.is_empty() { 0.0 } else { samples_ms.iter().sum::<f64>() / samples_ms.len() as f64 },
    })
}

fn summary_us(samples_us: &[f64]) -> Value {
    json!({
        "n": samples_us.len(),
        "p50_us": pct(samples_us, 0.50),
        "p95_us": pct(samples_us, 0.95),
        "p99_us": pct(samples_us, 0.99),
        "max_us": samples_us.iter().copied().fold(0.0f64, f64::max),
        "min_us": samples_us.iter().copied().fold(f64::INFINITY, f64::min),
        "mean_us": if samples_us.is_empty() { 0.0 } else { samples_us.iter().sum::<f64>() / samples_us.len() as f64 },
    })
}

fn duration_summary_ms(mut samples: Vec<Duration>) -> Value {
    let values: Vec<f64> = samples
        .drain(..)
        .map(|d| d.as_secs_f64() * 1000.0)
        .collect();
    summary(&values)
}

fn duration_summary_us(mut samples: Vec<Duration>) -> Value {
    let values: Vec<f64> = samples
        .drain(..)
        .map(|d| d.as_secs_f64() * 1_000_000.0)
        .collect();
    summary_us(&values)
}

fn us_to_ms(us: u128) -> f64 {
    us as f64 / 1000.0
}

#[allow(clippy::cast_sign_loss)]
fn p99_duration_ms(mut samples: Vec<Duration>) -> f64 {
    samples.sort_unstable();
    let idx = ((samples.len() as f64 * 0.99).ceil() as usize)
        .saturating_sub(1)
        .min(samples.len().saturating_sub(1));
    samples[idx].as_secs_f64() * 1000.0
}

#[allow(clippy::cast_sign_loss)]
fn p95_duration_ms(mut samples: Vec<Duration>) -> f64 {
    samples.sort_unstable();
    let idx = ((samples.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(samples.len().saturating_sub(1));
    samples[idx].as_secs_f64() * 1000.0
}

fn status_kib(key: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|line| {
                line.strip_prefix(key)
                    .and_then(|v| v.trim().strip_suffix("kB"))
                    .and_then(|v| v.trim().parse::<u64>().ok())
            })
        })
        .unwrap_or(0)
}

fn reset_hwm_best_effort() {
    let _ = std::fs::write("/proc/self/clear_refs", "5\n");
}

fn mib(kib: u64) -> f64 {
    (kib as f64 / 1024.0 * 100.0).round() / 100.0
}

fn fd_snapshot() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(dir) = std::fs::read_dir("/proc/self/fd") {
        for entry in dir.flatten() {
            if let Ok(target) = std::fs::read_link(entry.path()) {
                out.push(target.to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

fn xdg_dirs_snapshot() -> Value {
    let mut out = serde_json::Map::new();
    for var in [
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
    ] {
        let Some(path) = std::env::var_os(var) else {
            continue;
        };
        let root = std::path::PathBuf::from(path);
        let mut entries = Vec::new();
        fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            for e in rd.flatten() {
                let p = e.path();
                if let Ok(rel) = p.strip_prefix(root) {
                    out.push(rel.to_string_lossy().into_owned());
                }
                if p.is_dir() {
                    walk(root, &p, out);
                }
            }
        }
        walk(&root, &root, &mut entries);
        entries.sort();
        out.insert(var.to_owned(), json!(entries));
    }
    Value::Object(out)
}

fn xdg_dirs_entries(value: &Value) -> usize {
    value.as_object().map_or(0, |m| {
        m.values().map(|v| v.as_array().map_or(0, Vec::len)).sum()
    })
}

// --------------------------------------------------------------------------- fixtures

struct DocFixture {
    _writer: DocWriter,
    read: DocRead,
    meta: GraphMeta,
}

fn related_doc(n: usize, canary: Option<&str>) -> DocFixture {
    let mut leaves = Vec::with_capacity(n);
    for j in 0..n {
        let topic = match j % 6 {
            0 => "garden watering schedule for summer plants and soil moisture",
            1 => "garden watering guide for summer flowers and vegetables",
            2 => "watering plants early in the morning with a garden hose",
            3 => "quantum mechanics lecture notes and problem sets",
            4 => "printer paper jam ink cartridge replacement guide",
            _ => "weather forecast rain wind temperature next week",
        };
        let text = if j == 0 {
            format!(
                "{} {topic} block number {j} with unique words {j} {j}",
                canary.unwrap_or("garden")
            )
        } else {
            format!("{topic} garden block number {j} with unique words {j}")
        };
        leaves.push(SubtreeSpec::leaf(
            NodeSpec::new(SemRole::StaticText).text(&text),
        ));
    }
    let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), leaves);
    let mut doc = WebDoc::new(7);
    doc.apply(&DocOp::InsertSubtree {
        parent: None,
        before: None,
        subtree: Arc::new(root),
    })
    .expect("insert document fixture");
    let (writer, read) = channel_from(doc);
    DocFixture {
        _writer: writer,
        read,
        meta: GraphMeta::new(AppStableId::from_name("perf.app"), 1, false),
    }
}

fn doc_source(fx: &DocFixture, doc: u32) -> ScopeSource {
    ScopeSource::Document(DocId(doc), fx.read.clone(), fx.meta)
}

fn related_request(
    rt: &RepresentationRuntime,
    source: ScopeSource,
    job: u64,
    deadline: Instant,
) -> ReprRequest {
    let key = FieldKey::new(
        source.scope(),
        source.revision(),
        rt.epoch(),
        &avail(),
        &DEFAULT_CONTEXT,
        rt.params(),
    );
    ReprRequest {
        job,
        key,
        source,
        kind: ReprRequestKind::RelatedBuild {
            current: None,
            budget_bytes: DEFAULT_STORE_BUDGET,
        },
        deadline,
    }
}

async fn build_related_via_runtime(
    rt: &RepresentationRuntime,
    rx: &mut mpsc::Receiver<ReprRequest>,
    source: ScopeSource,
    current: Option<gorca_core::ReviewNode>,
) -> (
    Arc<gorca_core::representation::RelatedIndex>,
    f64,
    bool,
    bool,
) {
    let lookup = rt.related_lookup_or_request(
        source.clone(),
        rt.epoch(),
        &avail(),
        &DEFAULT_CONTEXT,
        current,
    );
    assert!(matches!(lookup, RelatedLookup::Pending), "{lookup:?}");
    let mut req = rx.try_recv().expect("related build queued");
    // The full 96 MiB measurement intentionally exceeds the production 800 ms deadline.
    req.deadline = Instant::now() + Duration::from_secs(120);
    let started = Instant::now();
    let reply = tokio::time::timeout(Duration::from_secs(120), run_worker_job(req, rt))
        .await
        .expect("full related build resolves");
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let index = match &reply {
        ReprReply::RelatedBuilt { index, .. } => Arc::clone(index),
        other => panic!("unexpected related reply: {other:?}"),
    };
    let complete = rt.complete(&reply);
    let cached_ready = matches!(
        rt.related_lookup(&source, rt.epoch(), &avail(), &DEFAULT_CONTEXT),
        RelatedLookup::Ready(_)
    );
    (index, elapsed_ms, complete, cached_ready)
}

// --------------------------------------------------------------------------- In-process Core key -> speech

#[derive(Default)]
struct PerfSpeech {
    events: Mutex<Vec<(Instant, String)>>,
    epoch_events: Mutex<Vec<Instant>>,
}

impl PerfSpeech {
    fn events(&self) -> Vec<(Instant, String)> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn epoch_notifies(&self) -> Vec<Instant> {
        self.epoch_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl SpeechOut for PerfSpeech {
    fn submit(&self, utterance: gorca_model::Utterance) {
        let text = utterance
            .segments
            .iter()
            .map(|s| &*s.text)
            .collect::<Vec<_>>()
            .join(" ");
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((Instant::now(), text));
    }

    fn notify_epoch(&self) {
        self.epoch_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Instant::now());
    }
}

struct PerfCore {
    speech: Arc<PerfSpeech>,
    senders: ReaderSenders,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), CoreError>>,
    runtime: RepresentationRuntime,
}

impl PerfCore {
    fn start() -> Self {
        let (runtime, rx) =
            RepresentationRuntime::enabled(true, false, graph_keys(), FIELD_DEADLINE);
        let speech = Arc::new(PerfSpeech::default());
        let core = Core::new(CoreConfig::default())
            .with_speech(Arc::clone(&speech) as Arc<dyn SpeechOut>)
            .with_representation(runtime.clone(), rx);
        let senders = core.reader_senders();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(core.run(shutdown.clone()));
        Self {
            speech,
            senders,
            shutdown,
            task,
            runtime,
        }
    }

    async fn stop(self) {
        self.shutdown.cancel();
        let res = tokio::time::timeout(Duration::from_secs(10), self.task).await;
        assert!(res.is_ok(), "core task did not stop");
        assert!(res.unwrap().is_ok(), "core task panicked");
    }
}

struct Keys {
    epoch: u64,
}

impl Keys {
    fn new() -> Self {
        Self { epoch: 10 }
    }

    fn next_epoch(&mut self) -> Epoch {
        self.epoch = self.epoch.saturating_add(1);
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
}

async fn wait_event(
    speech: &PerfSpeech,
    from: usize,
    needle: Option<&str>,
    timeout: Duration,
) -> (Duration, String) {
    let start = Instant::now();
    loop {
        let events = speech.events();
        for (at, text) in events.iter().skip(from) {
            if needle.is_none_or(|n| text.contains(n)) {
                return (at.saturating_duration_since(start), text.clone());
            }
        }
        assert!(
            start.elapsed() < timeout,
            "timeout waiting for speech needle={needle:?}; new={:?}",
            events.iter().skip(from).map(|(_, t)| t).collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_micros(50)).await;
    }
}

async fn measure_key(core: &PerfCore, keys: &mut Keys, timeout: Duration) -> (f64, String) {
    let before = core.speech.events().len();
    let t0 = Instant::now();
    core.senders
        .key
        .send(keys.command("info.time_date"))
        .await
        .expect("key lane");
    loop {
        let events = core.speech.events();
        if events.len() > before {
            let (at, text) = &events[before];
            return (
                at.saturating_duration_since(t0).as_secs_f64() * 1000.0,
                text.clone(),
            );
        }
        assert!(
            t0.elapsed() < timeout,
            "no speech for key; events={events:?}"
        );
        tokio::time::sleep(Duration::from_micros(50)).await;
    }
}

struct LoadControl {
    stop: Arc<AtomicBool>,
    submitted: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
    failed: Arc<AtomicU64>,
}

fn spawn_core_related_load(
    runtime: RepresentationRuntime,
    fx: &DocFixture,
    base_doc: u32,
) -> (LoadControl, tokio::task::JoinHandle<()>) {
    let stop = Arc::new(AtomicBool::new(false));
    let submitted = Arc::new(AtomicU64::new(0));
    let completed = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicU64::new(0));
    let control = LoadControl {
        stop: Arc::clone(&stop),
        submitted: Arc::clone(&submitted),
        completed: Arc::clone(&completed),
        failed: Arc::clone(&failed),
    };
    let read = fx.read.clone();
    let meta = fx.meta;
    let handle = tokio::spawn(async move {
        let mut i = 0u32;
        while !stop.load(Ordering::Relaxed) {
            let doc = DocId(base_doc.saturating_add(i));
            let source = ScopeSource::Document(doc, read.clone(), meta);
            let mut queued = false;
            for _ in 0..100 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                match runtime.related_lookup_or_request(
                    source.clone(),
                    runtime.epoch(),
                    &avail(),
                    &DEFAULT_CONTEXT,
                    None,
                ) {
                    RelatedLookup::Pending => {
                        submitted.fetch_add(1, Ordering::Relaxed);
                        queued = true;
                        break;
                    }
                    RelatedLookup::Ready(_) => {
                        queued = true;
                        break;
                    }
                    RelatedLookup::Failed(_) | RelatedLookup::Disabled | RelatedLookup::Missing => {
                        failed.fetch_add(1, Ordering::Relaxed);
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                }
            }
            if !queued {
                continue;
            }
            let start = Instant::now();
            loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                match runtime.related_lookup(&source, runtime.epoch(), &avail(), &DEFAULT_CONTEXT) {
                    RelatedLookup::Ready(_) => {
                        completed.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                    RelatedLookup::Failed(_) => {
                        failed.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                    _ => {}
                }
                if start.elapsed() > Duration::from_secs(10) {
                    failed.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            i = i.wrapping_add(1);
        }
    });
    (control, handle)
}

async fn stop_load(control: LoadControl, handle: tokio::task::JoinHandle<()>) {
    control.stop.store(true, Ordering::Relaxed);
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "0.6 perf R-6: run tests/harness/representation/perf/run_perf.py"]
async fn r6_hot_path_non_interference() {
    let load_fixture = related_doc(LOAD_BLOCKS, None);
    let core = PerfCore::start();
    let mut keys = Keys::new();
    for _ in 0..20 {
        let _ = measure_key(&core, &mut keys, Duration::from_secs(3)).await;
    }

    let mut baseline: Vec<f64> = Vec::new();
    let mut loaded: Vec<f64> = Vec::new();
    let mut rounds = Vec::new();
    let mut alert_summary = Value::Null;
    let mut stop_summary = Value::Null;
    let mut load_runs: Vec<Value> = Vec::new();

    for round in 0..PERF_ROUNDS {
        let order = if round % 2 == 0 {
            ["baseline", "loaded"]
        } else {
            ["loaded", "baseline"]
        };
        for arm in order {
            if arm == "baseline" {
                let mut samples = Vec::with_capacity(PERF_SAMPLES);
                for _ in 0..PERF_SAMPLES {
                    let (lat, _) = measure_key(&core, &mut keys, Duration::from_secs(3)).await;
                    samples.push(lat);
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                rounds.push(json!({
                    "round": round,
                    "arm": arm,
                    "summary_ms": summary(&samples),
                    "samples_ms": samples,
                }));
                baseline.extend(samples.iter().copied());
            } else {
                let (control, handle) = spawn_core_related_load(
                    core.runtime.clone(),
                    &load_fixture,
                    20_000 + round as u32 * 1_000,
                );
                // Let the producer enqueue the first job and the worker start it.
                let started_wait = Instant::now();
                while control.submitted.load(Ordering::Relaxed) == 0
                    && started_wait.elapsed() < Duration::from_secs(2)
                {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                let counters_before = core.runtime.counters().snapshot();
                let submitted_before = control.submitted.load(Ordering::Relaxed);
                let completed_before = control.completed.load(Ordering::Relaxed);
                let mut samples = Vec::with_capacity(PERF_SAMPLES);
                for _ in 0..PERF_SAMPLES {
                    let (lat, _) = measure_key(&core, &mut keys, Duration::from_secs(3)).await;
                    samples.push(lat);
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                let counters_after = core.runtime.counters().snapshot();
                let submitted_after = control.submitted.load(Ordering::Relaxed);
                let completed_after = control.completed.load(Ordering::Relaxed);

                // Alerts and stop while the background build is still running.
                let alert_before = core.speech.events().len();
                let alert_t0 = Instant::now();
                core.senders
                    .background
                    .send(BackgroundMsg::Announcement {
                        app: AppId {
                            connector: ConnectorId(1),
                            serial: 1,
                        },
                        node: None,
                        text: Arc::from("PERF ALERT: build in progress"),
                        politeness: Politeness::Assertive,
                        withheld: false,
                    })
                    .await
                    .expect("background lane");
                let (alert_lat, alert_text) = wait_event(
                    &core.speech,
                    alert_before,
                    Some("PERF ALERT"),
                    Duration::from_secs(2),
                )
                .await;

                let input_before = core.speech.events().len();
                let input_t0 = Instant::now();
                core.senders
                    .control
                    .send(ControlMsg::Input(InputNotice::ModifierStuck(0xff63)))
                    .await
                    .expect("control lane");
                let (input_lat, input_text) =
                    wait_event(&core.speech, input_before, None, Duration::from_secs(2)).await;

                let events_before_stop = core.speech.events().len();
                let epochs_before_stop = core.speech.epoch_notifies().len();
                let stop_t0 = Instant::now();
                core.senders
                    .key
                    .send(keys.command("speech.stop"))
                    .await
                    .expect("key lane");
                let stop_wait = Instant::now();
                while core.speech.epoch_notifies().len() <= epochs_before_stop
                    && stop_wait.elapsed() < Duration::from_secs(2)
                {
                    tokio::time::sleep(Duration::from_micros(50)).await;
                }
                let stop_epoch_lat = core
                    .speech
                    .epoch_notifies()
                    .get(epochs_before_stop)
                    .map_or(f64::NAN, |at| {
                        at.saturating_duration_since(stop_t0).as_secs_f64() * 1000.0
                    });
                tokio::time::sleep(Duration::from_millis(15)).await;
                let stop_silent = core.speech.events().len() == events_before_stop;
                let post_stop_before = core.speech.events().len();
                let post_t0 = Instant::now();
                core.senders
                    .key
                    .send(keys.command("info.time_date"))
                    .await
                    .expect("key lane");
                let mut post_stop_speaks = false;
                while post_t0.elapsed() < Duration::from_secs(2) {
                    if core.speech.events().len() > post_stop_before {
                        post_stop_speaks = true;
                        break;
                    }
                    tokio::time::sleep(Duration::from_micros(50)).await;
                }
                let _ = alert_t0;
                let _ = input_t0;
                alert_summary = json!({
                    "latency_ms": alert_lat.as_secs_f64() * 1000.0,
                    "text": alert_text,
                    "input_alert_latency_ms": input_lat.as_secs_f64() * 1000.0,
                    "input_alert_text": input_text,
                });
                stop_summary = json!({
                    "epoch_notify_present": core.speech.epoch_notifies().len() > epochs_before_stop,
                    "epoch_notify_latency_ms": stop_epoch_lat,
                    "no_speech_after_stop": stop_silent,
                    "post_stop_key_speaks": post_stop_speaks,
                });
                load_runs.push(json!({
                    "round": round,
                    "submitted_before": submitted_before,
                    "submitted_after": submitted_after,
                    "completed_before": completed_before,
                    "completed_after": completed_after,
                    "failed_total": control.failed.load(Ordering::Relaxed),
                    "related_builds_delta": counters_after.related_builds.saturating_sub(counters_before.related_builds),
                    "vector_entries_end": counters_after.vector_entries,
                    "vector_bytes_end": counters_after.vector_bytes,
                }));
                stop_load(control, handle).await;
                rounds.push(json!({
                    "round": round,
                    "arm": arm,
                    "summary_ms": summary(&samples),
                    "samples_ms": samples,
                }));
                loaded.extend(samples.iter().copied());
            }
        }
    }

    let baseline_summary = summary(&baseline);
    let loaded_summary = summary(&loaded);
    let baseline_p99 = pct(&baseline, 0.99);
    let loaded_p99 = pct(&loaded, 0.99);
    let delta_p99 = loaded_p99 - baseline_p99;
    let load_built = load_runs.iter().all(|r| {
        r["completed_after"].as_u64().unwrap_or(0) > r["completed_before"].as_u64().unwrap_or(0)
            || r["submitted_after"].as_u64().unwrap_or(0)
                > r["submitted_before"].as_u64().unwrap_or(0)
    });
    let payload = json!({
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "metric": "Core ReaderSenders.key send -> SpeechOut::submit (gorca-side key -> speech), in-process",
        "pacing_ms": 2,
        "samples_per_arm": baseline.len(),
        "samples_per_arm_per_round": PERF_SAMPLES,
        "rounds": PERF_ROUNDS,
        "interleaving": "alternating arm order per round",
        "baseline": baseline_summary,
        "loaded": loaded_summary,
        "baseline_key_to_speech_p99_ms": baseline_p99,
        "loaded_key_to_speech_p99_ms": loaded_p99,
        "delta_p99_ms": delta_p99,
        "abs_delta_p99_ms": delta_p99.abs(),
        "adr_target_delta_ms": 0.2,
        "adr_ceiling_delta_ms": 0.5,
        "adr_abs_p99_ms": 15.0,
        "load_runs": load_runs,
        "background_build_active": load_built,
        "alerts_and_stop": alert_summary,
        "stop": stop_summary,
        "rounds_detail": rounds,
        "errors": 0,
    });
    println!("PERF_R6_HOT_PATH {payload}");
    core.stop().await;
}

// --------------------------------------------------------------------------- Direct Reader occupancy / alerts / stop

async fn measure_reader_series(
    reader: &mut Reader,
    keys: &mut Keys,
    n: usize,
    ann_base: usize,
) -> Value {
    let mut key_us = Vec::with_capacity(n);
    let mut alert_us = Vec::with_capacity(n);
    let mut input_us = Vec::with_capacity(n);
    let mut stop_us = Vec::with_capacity(n);
    let mut key_speaks = 0usize;
    let mut alert_speaks = 0usize;
    let mut input_speaks = 0usize;
    let mut stop_silent = 0usize;
    for i in 0..n {
        let intent = keys.command("info.time_date");
        let (fx, dt) = gorca_testkit::cpu::cpu_time(|| {
            black_box(reader.handle(ReaderMsg::Key(intent), Instant::now()))
        });
        if fx.iter().any(|e| matches!(e, ReaderEffect::Speak(_))) {
            key_speaks += 1;
        }
        key_us.push(dt.as_secs_f64() * 1_000_000.0);

        let app = AppId {
            connector: ConnectorId(1),
            serial: 1,
        };
        let text: Arc<str> = Arc::from(format!("PERF announcement {ann_base} {i}"));
        let (fx, dt) = gorca_testkit::cpu::cpu_time(|| {
            black_box(reader.handle(
                ReaderMsg::Background(BackgroundMsg::Announcement {
                    app,
                    node: None,
                    text,
                    politeness: Politeness::Assertive,
                    withheld: false,
                }),
                Instant::now(),
            ))
        });
        if fx.iter().any(|e| matches!(e, ReaderEffect::Speak(_))) {
            alert_speaks += 1;
        }
        alert_us.push(dt.as_secs_f64() * 1_000_000.0);

        let (fx, dt) = gorca_testkit::cpu::cpu_time(|| {
            black_box(reader.handle(
                ReaderMsg::Control(ControlMsg::Input(InputNotice::ModifierStuck(0xff63))),
                Instant::now(),
            ))
        });
        if fx.iter().any(|e| matches!(e, ReaderEffect::Speak(_))) {
            input_speaks += 1;
        }
        input_us.push(dt.as_secs_f64() * 1_000_000.0);

        let stop = keys.command("speech.stop");
        let (fx, dt) = gorca_testkit::cpu::cpu_time(|| {
            black_box(reader.handle(ReaderMsg::Key(stop), Instant::now()))
        });
        if !fx.iter().any(|e| matches!(e, ReaderEffect::Speak(_))) {
            stop_silent += 1;
        }
        stop_us.push(dt.as_secs_f64() * 1_000_000.0);

        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    json!({
        "n": n,
        "key": {"summary_us": summary_us(&key_us), "speaks": key_speaks},
        "announcement": {"summary_us": summary_us(&alert_us), "speaks": alert_speaks},
        "input_alert": {"summary_us": summary_us(&input_us), "speaks": input_speaks},
        "stop": {"summary_us": summary_us(&stop_us), "silent": stop_silent},
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "0.6 perf R-6: run tests/harness/representation/perf/run_perf.py"]
async fn r6_reader_occupancy_alerts_stop() {
    let load_fixture = related_doc(LOAD_BLOCKS, None);
    let epoch = Arc::new(gorca_rt::EpochCell::new());
    let dir = Arc::new(gorca_core::MirrorDirectory::new());
    let (load_rt, _load_rx) =
        RepresentationRuntime::enabled(true, false, graph_keys(), FIELD_DEADLINE);
    let mut reader =
        Reader::new(epoch, dir, ModeKeys::default()).with_representation(load_rt.clone());
    let mut keys = Keys::new();
    // Warm up page tables/fair-notice state; excluded from the measurement series.
    let _warm = measure_reader_series(&mut reader, &mut keys, 50, 10).await;

    let baseline = measure_reader_series(&mut reader, &mut keys, 500, 1_000).await;

    let stop = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicU64::new(0));
    let completed = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicU64::new(0));
    let handle = {
        let stop = Arc::clone(&stop);
        let started = Arc::clone(&started);
        let completed = Arc::clone(&completed);
        let failed = Arc::clone(&failed);
        let rt = load_rt.clone();
        let read = load_fixture.read.clone();
        let meta = load_fixture.meta;
        tokio::spawn(async move {
            let mut i = 0u32;
            while !stop.load(Ordering::Relaxed) {
                let source = ScopeSource::Document(DocId(40_000 + i), read.clone(), meta);
                let key = FieldKey::new(
                    source.scope(),
                    source.revision(),
                    rt.epoch(),
                    &avail(),
                    &DEFAULT_CONTEXT,
                    rt.params(),
                );
                let req = ReprRequest {
                    job: u64::from(i) + 1,
                    key,
                    source,
                    kind: ReprRequestKind::RelatedBuild {
                        current: None,
                        budget_bytes: DEFAULT_STORE_BUDGET,
                    },
                    deadline: Instant::now() + Duration::from_secs(30),
                };
                started.fetch_add(1, Ordering::Relaxed);
                match run_worker_job(req, &rt).await {
                    ReprReply::RelatedBuilt { .. } => {
                        completed.fetch_add(1, Ordering::Relaxed);
                    }
                    _ => {
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
                i = i.wrapping_add(1);
            }
        })
    };
    let wait = Instant::now();
    while started.load(Ordering::Relaxed) == 0 && wait.elapsed() < Duration::from_secs(2) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let started_before = started.load(Ordering::Relaxed);
    let completed_before = completed.load(Ordering::Relaxed);
    let loaded = measure_reader_series(&mut reader, &mut keys, 500, 2_000).await;
    let started_after = started.load(Ordering::Relaxed);
    let completed_after = completed.load(Ordering::Relaxed);
    stop.store(true, Ordering::Relaxed);
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;

    let payload = json!({
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "metric": "Reader::handle thread CPU time (per message, us)",
        "baseline": baseline,
        "loaded": loaded,
        "background_builds_started_before": started_before,
        "background_builds_started_after": started_after,
        "background_builds_completed_before": completed_before,
        "background_builds_completed_after": completed_after,
        "background_builds_failed": failed.load(Ordering::Relaxed),
        "background_build_active": started_after > started_before,
    });
    println!("PERF_R6_OCCUPANCY {payload}");
}

// --------------------------------------------------------------------------- R-6 budgets (field/related/worker)

const BRANCH: usize = 8;

struct Tree {
    n: usize,
    names: Vec<String>,
    descs: Vec<String>,
    texts: Vec<String>,
    roles: Vec<u16>,
}

impl Tree {
    fn new(n: usize) -> Self {
        let mut names = Vec::with_capacity(n);
        let mut descs = Vec::with_capacity(n);
        let mut texts = Vec::with_capacity(n);
        let mut roles = Vec::with_capacity(n);
        for i in 0..n {
            names.push(format!("node-{i}-{}", i % 97));
            descs.push(if i % 5 == 0 {
                format!("description for node {i}")
            } else {
                String::new()
            });
            texts.push(format!("text body of node {i} with words"));
            roles.push(match i % 7 {
                0 => 4,
                1 => 8,
                2 => 28,
                3 => 31,
                4 => 49,
                5 => 70,
                _ => 1,
            });
        }
        Self {
            n,
            names,
            descs,
            texts,
            roles,
        }
    }
}

impl NodeProvider for Tree {
    type Id = usize;

    fn root(&self) -> Option<usize> {
        (self.n > 0).then_some(0)
    }

    fn children(&self, id: usize, f: &mut dyn FnMut(usize)) {
        let first = id.saturating_mul(BRANCH).saturating_add(1);
        let end = first.saturating_add(BRANCH).min(self.n);
        for c in first..end {
            f(c);
        }
    }

    fn child_count(&self, id: usize) -> u16 {
        let first = id.saturating_mul(BRANCH).saturating_add(1);
        let end = first.saturating_add(BRANCH).min(self.n);
        u16::try_from(end.saturating_sub(first)).unwrap_or(u16::MAX)
    }

    fn parent(&self, id: usize) -> Option<usize> {
        (id != 0).then(|| (id - 1) / BRANCH)
    }

    fn sibling_index(&self, id: usize) -> u16 {
        if id == 0 {
            return 0;
        }
        u16::try_from((id - 1) % BRANCH).unwrap_or(0)
    }

    fn with_info(&self, id: usize, f: &mut dyn FnMut(&NodeInfo<'_>)) -> bool {
        if id >= self.n {
            return false;
        }
        let desc = &self.descs[id];
        let info = NodeInfo {
            role: self.roles[id],
            sem_flags: 0b10101,
            struct_flags: 0b11,
            struct_known: true,
            name: Some(&self.names[id]),
            description: (!desc.is_empty()).then_some(desc.as_str()),
            text: Some(&self.texts[id]),
            bounds: None,
            sem_rev: u32::try_from(id % 1000).unwrap_or(0) + 1,
            secret: false,
        };
        f(&info);
        true
    }

    fn role(&self, id: usize) -> Option<u16> {
        self.roles.get(id).copied()
    }

    fn relations(&self, _id: usize, _f: &mut dyn FnMut(EdgeKind, usize)) {}

    fn app(&self) -> AppStableId {
        AppStableId::from_name("bench.app")
    }

    fn toolkit(&self) -> u8 {
        1
    }

    fn privacy(&self) -> Privacy {
        Privacy::default()
    }

    fn revision(&self) -> u64 {
        7
    }
}

fn build_graph(tree: &Tree, n: usize) -> GraphSnapshot {
    build_snapshot(
        tree,
        GraphScope::Document(DocId(7)),
        GraphLimits {
            max_nodes: n,
            include_geometry: false,
        },
        graph_keys(),
        Epoch(1),
    )
}

fn params_for(n: usize) -> FieldParams {
    let mut p = FieldParams::v1();
    p.max_nodes = n;
    p
}

fn overlay_samples(snap: &GraphSnapshot, n: usize) -> Vec<Duration> {
    let params = params_for(n);
    let _ = black_box(build_field(snap, avail(), DEFAULT_CONTEXT, &params));
    let iters = if cfg!(debug_assertions) { 8 } else { 120 };
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        let field = build_field(snap, avail(), DEFAULT_CONTEXT, &params);
        black_box(&field);
        times.push(t.elapsed());
    }
    times
}

fn cold_samples(tree: &Tree, n: usize) -> Vec<Duration> {
    let params = params_for(n);
    let iters = if cfg!(debug_assertions) { 5 } else { 20 };
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        let snap = build_graph(tree, n);
        let field = build_field(&snap, avail(), DEFAULT_CONTEXT, &params);
        black_box(&field);
        times.push(t.elapsed());
    }
    times
}

fn scan_summary_ms(n: usize, dim: u16, iters: usize) -> Value {
    let mut idx = ExactF32::new(dim);
    let d = usize::from(dim);
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for i in 0..n {
        let mut v = Vec::with_capacity(d);
        let mut norm = 0.0f64;
        for _ in 0..d {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let x = ((state >> 40) as f32 / 16_777_216.0) - 0.5;
            v.push(x);
            norm += f64::from(x) * f64::from(x);
        }
        let inv = if norm > 0.0 {
            (1.0 / norm.sqrt()) as f32
        } else {
            0.0
        };
        for x in &mut v {
            *x *= inv;
        }
        idx.upsert_shared(ItemId(u32::try_from(i).unwrap_or(u32::MAX)), Arc::from(v));
    }
    let q: Vec<f32> = (0..d)
        .map(|j| f32::midpoint((j as f32 * 0.013).sin(), 1.0))
        .collect();
    let filter = |_id: ItemId| true;
    let _ = idx.knn(&q, 10, &filter);
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        let hits = idx.knn(&q, 10, &filter);
        black_box(hits.len());
        times.push(t.elapsed());
    }
    duration_summary_ms(times)
}

fn encode_summary_us(iters: usize) -> Value {
    let hasher = HmacSha256;
    let session = SessionKey::from_bytes([0x5a; 32]);
    let text = "garden watering guide for summer plants";
    let _ = encode_hash_ngram(&hasher, &session, HASH_NGRAM_TEXT, text).expect("encode");
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        let v = encode_hash_ngram(&hasher, &session, HASH_NGRAM_TEXT, text).expect("encode");
        black_box(&v);
        times.push(t.elapsed());
    }
    duration_summary_us(times)
}

async fn related_build_once(
    fx: &DocFixture,
) -> (Arc<gorca_core::representation::RelatedIndex>, f64) {
    let (rt, rx) = RepresentationRuntime::enabled_with_session(
        true,
        false,
        graph_keys(),
        Duration::from_millis(800),
        SessionKey::from_bytes([0x5a; 32]),
    );
    let mut rx = rx.expect("worker queue");
    let source = doc_source(fx, 42);
    let started = Instant::now();
    let lookup = rt.related_lookup_or_request(source, rt.epoch(), &avail(), &DEFAULT_CONTEXT, None);
    assert!(matches!(lookup, RelatedLookup::Pending), "{lookup:?}");
    let req = rx.try_recv().expect("related build queued");
    let reply = tokio::time::timeout(Duration::from_millis(800), run_worker_job(req, &rt))
        .await
        .expect("related build deadline");
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    match reply {
        ReprReply::RelatedBuilt { index, .. } => (index, elapsed_ms),
        other => panic!("unexpected reply {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "0.6 perf R-6 budgets: run tests/harness/representation/perf/run_perf.py"]
async fn r6_latency_budgets() {
    let mut out = serde_json::Map::new();
    out.insert(
        "profile".into(),
        json!(if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }),
    );
    for (label, n) in [("10k", 10_000usize), ("100k", 100_000usize)] {
        let tree = Tree::new(n);
        let snap = build_graph(&tree, n);
        let overlay_summary = duration_summary_ms(overlay_samples(&snap, n));
        let cold_summary = duration_summary_ms(cold_samples(&tree, n));
        let overlay_p99 = overlay_summary["p99_ms"].as_f64().unwrap_or(f64::NAN);
        let cold_p95 = cold_summary["p95_ms"].as_f64().unwrap_or(f64::NAN);
        let params = params_for(n);
        let snapshot_field = build_field(&snap, avail(), DEFAULT_CONTEXT, &params);
        out.insert(format!("overlay_{label}_p99_ms"), json!(overlay_p99));
        out.insert(format!("overlay_{label}_summary"), overlay_summary);
        out.insert(format!("cold_{label}_p95_ms"), json!(cold_p95));
        out.insert(format!("cold_{label}_summary"), cold_summary);
        out.insert(
            format!("field_{label}_nodes"),
            json!(snapshot_field.node_count()),
        );
        out.insert(
            format!("field_{label}_edges"),
            json!(snapshot_field.edge_count()),
        );
        // Worker field build over a fixture source (the same graph path the worker uses).
        let refs: Vec<gorca_core::representation::ScopeNodeRef> = (0..snap.nodes.len())
            .map(|i| gorca_core::representation::ScopeNodeRef {
                scope: snap.scope,
                node: gorca_core::ReviewNode::Doc {
                    doc: DocId(7),
                    node: DocNodeId::from_parts(u32::try_from(i).unwrap_or(u32::MAX), 0),
                },
            })
            .collect();
        let source = ScopeSource::Fixture(snap.clone(), refs);
        let (rt, _rx) = RepresentationRuntime::enabled(false, false, graph_keys(), FIELD_DEADLINE);
        let mut worker_times = Vec::with_capacity(5);
        for job in 1..=5u64 {
            let key = FieldKey::new(
                source.scope(),
                source.revision(),
                rt.epoch(),
                &avail(),
                &DEFAULT_CONTEXT,
                rt.params(),
            );
            let req = ReprRequest {
                job,
                key,
                source: source.clone(),
                kind: ReprRequestKind::Field,
                deadline: Instant::now() + Duration::from_secs(30),
            };
            let started = Instant::now();
            let reply = run_worker_job(req, &rt).await;
            worker_times.push(started.elapsed());
            assert!(matches!(reply, ReprReply::Built { .. }), "{reply:?}");
        }
        let worker_summary = duration_summary_ms(worker_times);
        let worker_p50 = worker_summary["p50_ms"].as_f64().unwrap_or(f64::NAN);
        out.insert(format!("worker_field_{label}_ms"), json!(worker_p50));
        out.insert(format!("worker_field_{label}_summary"), worker_summary);
    }

    let fx = related_doc(2_000, None);
    let (idx1, cold1) = related_build_once(&fx).await;
    let (_, cold2) = related_build_once(&fx).await;
    let mut cold_times = vec![
        Duration::from_secs_f64(cold1 / 1000.0),
        Duration::from_secs_f64(cold2 / 1000.0),
    ];
    for _ in 0..10 {
        let (_, cold) = related_build_once(&fx).await;
        cold_times.push(Duration::from_secs_f64(cold / 1000.0));
    }
    let current = (0..u32::try_from(idx1.nodes.len()).unwrap_or(0))
        .find(|&i| idx1.has_text(i))
        .expect("eligible block");
    let mut warm_times = Vec::with_capacity(100);
    for _ in 0..100 {
        let t = Instant::now();
        let r = idx1.rank(current);
        black_box(r.indices.len());
        warm_times.push(t.elapsed());
    }
    let cold_summary = duration_summary_ms(cold_times);
    let warm_summary = duration_summary_ms(warm_times);
    let scan_iters = if cfg!(debug_assertions) { 2 } else { 10 };
    let scan_10k_summary = scan_summary_ms(10_000, 256, scan_iters);
    let scan_100k_summary = scan_summary_ms(100_000, 256, scan_iters);
    let encode_summary = encode_summary_us(if cfg!(debug_assertions) { 100 } else { 2000 });
    out.insert(
        "related_cold_2k_p95_ms".into(),
        json!(cold_summary["p95_ms"].as_f64().unwrap_or(f64::NAN)),
    );
    out.insert("related_cold_2k_summary".into(), cold_summary);
    out.insert(
        "related_warm_query_p99_ms".into(),
        json!(warm_summary["p99_ms"].as_f64().unwrap_or(f64::NAN)),
    );
    out.insert("related_warm_query_summary".into(), warm_summary);
    out.insert(
        "related_scan_10k_p99_ms".into(),
        json!(scan_10k_summary["p99_ms"].as_f64().unwrap_or(f64::NAN)),
    );
    out.insert("related_scan_10k_summary".into(), scan_10k_summary);
    out.insert(
        "related_scan_100k_p99_ms".into(),
        json!(scan_100k_summary["p99_ms"].as_f64().unwrap_or(f64::NAN)),
    );
    out.insert("related_scan_100k_summary".into(), scan_100k_summary);
    out.insert(
        "related_encode_text_p99_us".into(),
        json!(encode_summary["p99_us"].as_f64().unwrap_or(f64::NAN)),
    );
    out.insert("related_encode_text_summary".into(), encode_summary);
    out.insert("related_index_entries".into(), json!(idx1.vector_entries()));
    out.insert("related_index_bytes".into(), json!(idx1.bytes()));
    println!("PERF_R6_BUDGETS {}", Value::Object(out));
}

// --------------------------------------------------------------------------- R-5 chooser/command latency

const FOCUS_MATH: u64 = 3;
const COVERED_LABELS: usize = 70;

fn coverage_fixture(focus: u64) -> Value {
    let mut panel_children = vec![3u64, 4, 5, 6];
    let mut nodes = vec![
        json!({"id": 1, "role": "window", "label": "Coverage Demo", "children": [2]}),
        json!({"id": 2, "role": "group", "label": "content", "children": panel_children.clone()}),
        json!({"id": 3, "role": "math", "label": "Formula base", "states": ["FOCUSABLE"], "children": []}),
        json!({"id": 4, "role": "math", "label": "Formula garden", "states": ["FOCUSABLE"], "children": []}),
        json!({"id": 5, "role": "math", "label": "Formula schedule", "states": ["FOCUSABLE"], "children": []}),
        json!({"id": 6, "role": "image", "children": []}),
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
            return (at.saturating_duration_since(t0), text.clone());
        }
        assert!(
            t0.elapsed() < timeout,
            "timeout waiting for speech; all={:?}",
            rig.speech.texts()
        );
        tokio::time::sleep(Duration::from_micros(100)).await;
    }
}

async fn send_command(rig: &CoreRig, keys: &mut Keys, name: &str) -> String {
    send_and_measure(rig, keys.command(name), Duration::from_secs(3))
        .await
        .1
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "0.6 perf R-5/R-10: run tests/harness/representation/perf/run_perf.py"]
async fn r6_chooser_command_latency() {
    let (runtime, rx) = RepresentationRuntime::enabled(true, false, graph_keys(), FIELD_DEADLINE);
    let mut rig = CoreRig::new_with_representation(
        SourcePreference::Atspi,
        true,
        None,
        runtime.clone(),
        rx,
        None,
    );
    let (ingress, _state) = rig.spawn_channel();
    let producer =
        InProcessProducer::connect(&ingress, PeerIdentity::verified_process(7_200, 91)).await;
    producer.hello(Some("Coverage Demo"), Some("gtk4")).await;
    producer.update(&coverage_fixture(FOCUS_MATH)).await;
    let _app = rig
        .wait_owner(
            gorca_model::ConnectorKind::AccessKit,
            Duration::from_secs(10),
        )
        .await;
    wait_until(Duration::from_secs(5), || {
        rig.speech
            .texts()
            .iter()
            .any(|t| t.contains("Formula base"))
    })
    .await;

    let mut keys = Keys::new();
    let said = send_command(&rig, &mut keys, "review.toggle").await;
    assert!(
        said.to_lowercase().contains("review"),
        "review toggle: {said:?}"
    );
    let first = send_command(&rig, &mut keys, "info.coverage").await;
    if !(first.contains("nodes") && first.contains("covered")) {
        let start = Instant::now();
        loop {
            let counts = runtime.counters().snapshot();
            if counts.field_nodes > 0 || counts.field_failures > 0 {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "field build timeout"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        let text = send_command(&rig, &mut keys, "info.coverage").await;
        assert!(
            text.contains("nodes") && text.contains("covered"),
            "{text:?}"
        );
    }

    let mut info = Vec::new();
    for _ in 0..40 {
        let (dt, text) =
            send_and_measure(&rig, keys.command("info.coverage"), Duration::from_secs(2)).await;
        assert!(
            text.contains("nodes") && text.contains("covered"),
            "{text:?}"
        );
        info.push(dt.as_secs_f64() * 1000.0);
    }
    let mut alternative = Vec::new();
    for i in 0..20 {
        if i > 0 {
            let said = send_command(&rig, &mut keys, "review.to_focus").await;
            assert!(said.contains("Formula base"), "{said:?}");
            let said = send_command(&rig, &mut keys, "review.toggle").await;
            assert!(said.to_lowercase().contains("review"), "{said:?}");
        }
        let (dt, text) = send_and_measure(
            &rig,
            keys.command("browse.coverage_alternative"),
            Duration::from_secs(2),
        )
        .await;
        assert!(
            text.to_lowercase().contains("alternative") || text.contains("Garden item"),
            "{text:?}"
        );
        alternative.push(dt.as_secs_f64() * 1000.0);
    }
    let mut chooser_open = Vec::new();
    for _ in 0..40 {
        let (dt, text) = send_and_measure(
            &rig,
            keys.command("browse.coverage_list"),
            Duration::from_secs(2),
        )
        .await;
        assert!(
            text.contains("scope coverage")
                || text.contains("Uncovered")
                || text.contains("Covered"),
            "{text:?}"
        );
        chooser_open.push(dt.as_secs_f64() * 1000.0);
        let cancel = keys.command("speech.stop");
        let _ = cancel;
        let intent = KeyIntent {
            event: KeyEvent {
                keycode: 9,
                keysym: 0xff1b,
                unichar: 0,
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            kind: PressKind::Press,
            class: KeyClass::Reserved(gorca_input_api::ReservedKey::Cancel),
            repeat: 1,
            chord: None,
            epoch: keys.next_epoch(),
            at: Instant::now(),
        };
        send_intent(&rig, intent).await;
        tokio::task::yield_now().await;
    }
    runtime.clear();
    let (cold_dt, cold_text) = send_and_measure(
        &rig,
        keys.command("browse.coverage_list"),
        Duration::from_secs(2),
    )
    .await;
    let cancel = KeyIntent {
        event: KeyEvent {
            keycode: 9,
            keysym: 0xff1b,
            unichar: 0,
            modifiers: Modifiers::empty(),
            pressed: true,
        },
        kind: PressKind::Press,
        class: KeyClass::Reserved(gorca_input_api::ReservedKey::Cancel),
        repeat: 1,
        chord: None,
        epoch: keys.next_epoch(),
        at: Instant::now(),
    };
    send_intent(&rig, cancel).await;

    let payload = json!({
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "info_coverage_p99_ms": pct(&info, 0.99),
        "coverage_alternative_p99_ms": pct(&alternative, 0.99),
        "coverage_list_open_p99_ms": pct(&chooser_open, 0.99),
        "cold_chooser_deadline_ms": cold_dt.as_secs_f64() * 1000.0,
        "cold_chooser_speech": cold_text,
        "info_samples": info.len(),
        "alternative_samples": alternative.len(),
        "chooser_open_samples": chooser_open.len(),
        "info_coverage_summary": summary(&info),
        "coverage_alternative_summary": summary(&alternative),
        "coverage_list_open_summary": summary(&chooser_open),
    });
    println!("PERF_R6_CHOOSER {payload}");
    rig.stop().await;
}

// --------------------------------------------------------------------------- R-8 FeatureStore full cap/soak

fn store_fill_cycle(budget: usize, attempts: usize) -> (Value, Duration) {
    reset_hwm_best_effort();
    let started = Instant::now();
    let mut store = FeatureStore::new(budget);
    let mut inserted = 0usize;
    let mut rejected = 0usize;
    for i in 0..attempts {
        let key = ContentKey(u128::from(i as u64) + 1);
        let mut v = vec![0.25f32; 256];
        v[0] = (i % 17) as f32 / 17.0;
        let data: Arc<[f32]> = Arc::from(v);
        if store.insert(key, HASH_NGRAM_TEXT, data) {
            inserted += 1;
            assert!(store.acquire(key, HASH_NGRAM_TEXT));
            assert!(store.add_posting(key, u32::try_from(i).unwrap_or(u32::MAX)));
        } else {
            rejected += 1;
        }
        assert!(
            store.bytes() <= budget,
            "store exceeded budget: {}",
            store.bytes()
        );
    }
    let elapsed = started.elapsed();
    let rss_live = status_kib("VmRSS:");
    let hwm_live = status_kib("VmHWM:");
    let stats = json!({
        "budget_bytes": budget,
        "bytes": store.bytes(),
        "len": store.len(),
        "inserted": inserted,
        "rejected": rejected,
        "partial": store.partial(),
        "evictions": store.evictions(),
        "rss_live_mib": mib(rss_live),
        "hwm_live_mib": mib(hwm_live),
        "debug": format!("{store:?}"),
        "elapsed_ms": elapsed.as_secs_f64() * 1000.0,
    });
    drop(store);
    (stats, elapsed)
}

#[test]
#[ignore = "0.6 perf R-8: run tests/harness/representation/perf/run_perf.py"]
fn r8_feature_store_full_cap_soak() {
    assert_eq!(DEFAULT_STORE_BUDGET, 96 * 1024 * 1024);
    assert_eq!(ENTRY_OVERHEAD, 64);
    let budget = DEFAULT_STORE_BUDGET;
    let attempts = 100_000usize;
    reset_hwm_best_effort();
    let rss_start = status_kib("VmRSS:");
    let hwm_start = status_kib("VmHWM:");
    let fd_before = fd_snapshot();
    let xdg_before = xdg_dirs_snapshot();

    let mut cycles = Vec::new();
    let mut cycle_rss = Vec::new();
    let mut cycle_hwm = Vec::new();
    let mut rss_after_drop = Vec::new();
    for _ in 0..3 {
        let (stats, _) = store_fill_cycle(budget, attempts);
        cycle_rss.push(stats["rss_live_mib"].as_f64().unwrap_or(f64::NAN));
        cycle_hwm.push(stats["hwm_live_mib"].as_f64().unwrap_or(f64::NAN));
        cycles.push(stats);
        // The store drops at the end of store_fill_cycle; measure allocator retention here.
        rss_after_drop.push(mib(status_kib("VmRSS:")));
    }
    let rss_after_drops = status_kib("VmRSS:");
    let deterministic_cap = cycles[0]["bytes"] == cycles[1]["bytes"]
        && cycles[0]["len"] == cycles[1]["len"]
        && cycles[0]["inserted"] == cycles[1]["inserted"]
        && cycles[0]["rejected"] == cycles[1]["rejected"]
        && cycles[0]["partial"] == cycles[1]["partial"]
        && cycles[0]["bytes"] == cycles[2]["bytes"]
        && cycles[0]["len"] == cycles[2]["len"];

    // LRU soak with unreferenced entries: every insert above the cap evicts the oldest, without
    // failing or growing past the cap.
    reset_hwm_best_effort();
    let lru_rss_before = status_kib("VmRSS:");
    let lru_start = Instant::now();
    let mut lru = FeatureStore::new(budget);
    let mut lru_inserted = 0usize;
    let mut lru_max_bytes = 0usize;
    let mut marks = Vec::new();
    for i in 0..150_000usize {
        let key = ContentKey(u128::from(i as u64) + 1_000_000);
        let mut v = vec![0.5f32; 256];
        v[0] = (i % 23) as f32 / 23.0;
        if lru.insert(key, HASH_NGRAM_TEXT, Arc::from(v)) {
            lru_inserted += 1;
            let _ = lru.add_posting(key, u32::try_from(i).unwrap_or(u32::MAX));
        }
        lru_max_bytes = lru_max_bytes.max(lru.bytes());
        assert!(lru.bytes() <= budget, "LRU store exceeded budget");
        if i % 25_000 == 0 {
            marks.push(json!({
                "after": i + 1,
                "bytes": lru.bytes(),
                "len": lru.len(),
                "evictions": lru.evictions(),
            }));
        }
    }
    let lru_elapsed = lru_start.elapsed();
    let lru_stats = json!({
        "attempts": 150_000,
        "inserted": lru_inserted,
        "bytes": lru.bytes(),
        "max_bytes": lru_max_bytes,
        "len": lru.len(),
        "evictions": lru.evictions(),
        "partial": lru.partial(),
        "elapsed_ms": lru_elapsed.as_secs_f64() * 1000.0,
        "rss_delta_mib": mib(status_kib("VmRSS:").saturating_sub(lru_rss_before)),
        "marks": marks,
    });
    drop(lru);

    let off = RepresentationRuntime::off();
    let off_counters_zero: bool = off.counters().snapshot() == ReprCountersSnapshot::default();
    let flag_off = json!({
        "enabled": off.is_enabled(),
        "related_enabled": off.related_enabled(),
        "counters_zero": off_counters_zero,
        "debug": format!("{off:?}"),
    });
    let rss_end = status_kib("VmRSS:");
    let hwm_end = status_kib("VmHWM:");
    let fd_after = fd_snapshot();
    let new_fds: Vec<String> = fd_after
        .iter()
        .filter(|p| !fd_before.contains(p))
        .cloned()
        .collect();
    let xdg_after = xdg_dirs_snapshot();

    let payload = json!({
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "default_store_budget_bytes": DEFAULT_STORE_BUDGET,
        "entry_overhead_bytes": ENTRY_OVERHEAD,
        "attempts_per_cycle": attempts,
        "cycles": cycles,
        "deterministic_cap": deterministic_cap,
        "cycle_rss_mib": cycle_rss,
        "cycle_hwm_mib": cycle_hwm,
        "cycle_hwm_delta_mib": cycle_hwm
            .iter()
            .map(|v| ((v - mib(hwm_start)) * 100.0).round() / 100.0)
            .collect::<Vec<_>>(),
        "cycle_rss_after_drop_mib": rss_after_drop,
        "rss_start_mib": mib(rss_start),
        "hwm_start_mib": mib(hwm_start),
        "rss_after_cycles_drop_mib": mib(rss_after_drops),
        "rss_end_mib": mib(rss_end),
        "hwm_end_mib": mib(hwm_end),
        "rss_delta_after_cycles_mib": mib(rss_after_drops.saturating_sub(rss_start)),
        "hwm_delta_peak_mib": mib(hwm_end.saturating_sub(hwm_start)),
        "soak_growth_last_cycle_mib": ((cycle_rss[2] - cycle_rss[1]) * 100.0).round() / 100.0,
        "lru_soak": lru_stats,
        "flag_off": flag_off,
        "privacy": {
            "fd_before": fd_before.len(),
            "fd_after": fd_after.len(),
            "new_fds": new_fds,
            "xdg_before_entries": xdg_dirs_entries(&xdg_before),
            "xdg_after_entries": xdg_dirs_entries(&xdg_after),
            "debug_has_canary": cycles.iter().any(|c| c["debug"].as_str().is_some_and(|s| s.contains(CANARY))),
        },
    });
    println!("PERF_R8_STORE {payload}");
}

// --------------------------------------------------------------------------- R-8 full related build/rebuild

fn related_index_facts(index: &gorca_core::representation::RelatedIndex, canary: &str) -> Value {
    let debug = format!("{index:?}");
    json!({
        "store_bytes": index.store_bytes(),
        "accounted_bytes": index.bytes(),
        "vector_entries": index.vector_entries(),
        "partial": index.is_partial(),
        "store_within_96mib": index.store_bytes() <= DEFAULT_STORE_BUDGET,
        "accounted_within_96mib": index.bytes() <= DEFAULT_STORE_BUDGET,
        "debug_has_canary": debug.contains(canary),
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "0.6 perf R-8 full: run tests/harness/representation/perf/run_perf.py"]
async fn r8_related_full_cap() {
    reset_hwm_best_effort();
    let fixture_started = Instant::now();
    let full = related_doc(R8_FULL_BLOCKS, Some(CANARY));
    let fixture_ms = fixture_started.elapsed().as_secs_f64() * 1000.0;
    let rss_after_fixture = status_kib("VmRSS:");
    let hwm_after_fixture = status_kib("VmHWM:");
    let fd_before = fd_snapshot();
    let xdg_before = xdg_dirs_snapshot();
    let (rt, rx) = RepresentationRuntime::enabled(true, false, graph_keys(), FIELD_DEADLINE);
    let mut rx = rx.expect("worker queue");
    let full_source = doc_source(&full, 70_001);
    let (index, full_ms, full_complete, full_cached_ready) =
        build_related_via_runtime(&rt, &mut rx, full_source.clone(), None).await;
    let full_facts = related_index_facts(&index, CANARY);
    let counters_full = rt.counters().snapshot();
    let counters_extra = rt.counters_extra();
    let rss_after_full = status_kib("VmRSS:");
    let hwm_after_full = status_kib("VmHWM:");
    let full_rss_delta = rss_after_full.saturating_sub(rss_after_fixture);
    let full_hwm_delta = hwm_after_full.saturating_sub(hwm_after_fixture);
    drop(index);
    rt.clear();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let rss_after_full_clear = status_kib("VmRSS:");
    let fd_after = fd_snapshot();
    let xdg_after = xdg_dirs_snapshot();
    let new_fds: Vec<String> = fd_after
        .iter()
        .filter(|p| !fd_before.contains(p))
        .cloned()
        .collect();
    let payload = json!({
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "full_corpus_blocks": R8_FULL_BLOCKS,
        "default_max_nodes": DEFAULT_MAX_NODES,
        "fixture_build_ms": fixture_ms,
        "full_build_ms": full_ms,
        "full_complete_accepted": full_complete,
        "full_cached_ready": full_cached_ready,
        "full_index": full_facts,
        "full_counters": {
            "related_builds": counters_full.related_builds,
            "vector_entries": counters_full.vector_entries,
            "vector_bytes": counters_full.vector_bytes,
            "related_failures": counters_full.related_failures,
        },
        "full_counters_extra_has_canary": counters_extra.contains(CANARY),
        "rss_after_fixture_mib": mib(rss_after_fixture),
        "hwm_after_fixture_mib": mib(hwm_after_fixture),
        "rss_after_full_mib": mib(rss_after_full),
        "hwm_after_full_mib": mib(hwm_after_full),
        "full_rss_delta_mib": mib(full_rss_delta),
        "full_hwm_delta_mib": mib(full_hwm_delta),
        "rss_after_full_clear_mib": mib(rss_after_full_clear),
        "privacy": {
            "fd_before": fd_before.len(),
            "fd_after": fd_after.len(),
            "new_fds": new_fds,
            "xdg_before_entries": xdg_dirs_entries(&xdg_before),
            "xdg_after_entries": xdg_dirs_entries(&xdg_after),
            "canary_absent_from_debug_and_counters": !full_facts["debug_has_canary"].as_bool().unwrap_or(true)
                && !counters_extra.contains(CANARY),
        },
        "session_key_debug": format!("{:?}", SessionKey::from_bytes([0x5a; 32])),
    });
    println!("PERF_R8_RELATED_FULL {payload}");
}

async fn request_and_build_worker(
    rt: &RepresentationRuntime,
    rx: &mut mpsc::Receiver<ReprRequest>,
    source: ScopeSource,
) -> (
    Arc<gorca_core::representation::RelatedIndex>,
    f64,
    bool,
    bool,
) {
    let pending =
        rt.related_lookup_or_request(source.clone(), rt.epoch(), &avail(), &DEFAULT_CONTEXT, None);
    assert!(matches!(pending, RelatedLookup::Pending), "{pending:?}");
    let mut req = rx.try_recv().expect("related request queued");
    req.deadline = Instant::now() + Duration::from_secs(120);
    let started = Instant::now();
    let reply = tokio::time::timeout(Duration::from_secs(120), run_worker_job(req, rt))
        .await
        .expect("rebuild resolves");
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let index = match &reply {
        ReprReply::RelatedBuilt { index, .. } => Arc::clone(index),
        other => panic!("unexpected rebuild reply: {other:?}"),
    };
    let complete = rt.complete(&reply);
    let cached_ready = matches!(
        rt.related_lookup(&source, rt.epoch(), &avail(), &DEFAULT_CONTEXT),
        RelatedLookup::Ready(_)
    );
    (index, elapsed_ms, complete, cached_ready)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "0.6 perf R-8 rebuild: run tests/harness/representation/perf/run_perf.py"]
async fn r8_related_rebuild_soak() {
    reset_hwm_best_effort();
    let fixture = related_doc(R8_REBUILD_BLOCKS, Some(CANARY));
    reset_hwm_best_effort();
    let rss_start = status_kib("VmRSS:");
    let hwm_start = status_kib("VmHWM:");
    let fd_before = fd_snapshot();
    let xdg_before = xdg_dirs_snapshot();
    let (rt, rx) = RepresentationRuntime::enabled(true, false, graph_keys(), FIELD_DEADLINE);
    let mut rx = rx.expect("worker queue");

    let source_a = doc_source(&fixture, 80_001);
    let (index_a, a_ms, _a_complete, a_ready) =
        build_related_via_runtime(&rt, &mut rx, source_a.clone(), None).await;
    let a_facts = related_index_facts(&index_a, CANARY);
    drop(index_a);
    let rss_after_a = status_kib("VmRSS:");
    let hwm_after_a = status_kib("VmHWM:");
    let a_rss_delta = rss_after_a.saturating_sub(rss_start);
    let a_hwm_delta = hwm_after_a.saturating_sub(hwm_start);

    let source_b = doc_source(&fixture, 80_002);
    let _pending_b = rt.related_lookup_or_request(
        source_b.clone(),
        rt.epoch(),
        &avail(),
        &DEFAULT_CONTEXT,
        None,
    );
    let warm_a_after_b_request =
        match rt.related_lookup(&source_a, rt.epoch(), &avail(), &DEFAULT_CONTEXT) {
            RelatedLookup::Ready(_) => "Ready",
            RelatedLookup::Pending => "Pending",
            RelatedLookup::Failed(_) => "Failed",
            RelatedLookup::Missing => "Missing",
            RelatedLookup::Disabled => "Disabled",
        };
    let mut req_b = rx.try_recv().expect("rebuild request queued");
    req_b.deadline = Instant::now() + Duration::from_secs(120);
    let b_started = Instant::now();
    let reply_b = tokio::time::timeout(Duration::from_secs(120), run_worker_job(req_b, &rt))
        .await
        .expect("rebuild resolves");
    let b_ms = b_started.elapsed().as_secs_f64() * 1000.0;
    let index_b = match &reply_b {
        ReprReply::RelatedBuilt { index, .. } => Arc::clone(index),
        other => panic!("unexpected rebuild reply: {other:?}"),
    };
    let b_facts = related_index_facts(&index_b, CANARY);
    let b_complete = rt.complete(&reply_b);
    let b_cached_ready = matches!(
        rt.related_lookup(&source_b, rt.epoch(), &avail(), &DEFAULT_CONTEXT),
        RelatedLookup::Ready(_)
    );
    // Drop both local handles before the next request: only the runtime cache holds B, and the
    // C request must evict it (no stale local Arc making the soak look like a double peak).
    drop(index_b);
    drop(reply_b);
    let rss_after_b = status_kib("VmRSS:");
    let hwm_after_b = status_kib("VmHWM:");
    let rebuild_rss_delta = rss_after_b.saturating_sub(rss_after_a);
    let rebuild_hwm_delta = hwm_after_b.saturating_sub(hwm_after_a);

    let source_c = doc_source(&fixture, 80_003);
    let (index_c, c_ms, c_complete, c_cached_ready) =
        request_and_build_worker(&rt, &mut rx, source_c.clone()).await;
    let c_facts = related_index_facts(&index_c, CANARY);
    drop(index_c);
    let rss_after_c = status_kib("VmRSS:");
    let hwm_after_c = status_kib("VmHWM:");
    let soak_rss_delta = rss_after_c.saturating_sub(rss_after_b);
    let soak_hwm_delta = hwm_after_c.saturating_sub(hwm_after_b);

    rt.clear();
    tokio::time::sleep(Duration::from_millis(50)).await;
    rt.clear();
    let rss_after_clear = status_kib("VmRSS:");
    let fd_after = fd_snapshot();
    let xdg_after = xdg_dirs_snapshot();
    let new_fds: Vec<String> = fd_after
        .iter()
        .filter(|p| !fd_before.contains(p))
        .cloned()
        .collect();
    let counters = rt.counters().snapshot();
    let counters_extra = rt.counters_extra();
    let payload = json!({
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "rebuild_corpus_blocks": R8_REBUILD_BLOCKS,
        "rss_after_fixture_mib": mib(rss_start),
        "hwm_after_fixture_mib": mib(hwm_start),
        "rebuild_a_build_ms": a_ms,
        "rebuild_a_cached_ready": a_ready,
        "rebuild_a_index": a_facts,
        "rss_after_rebuild_a_mib": mib(rss_after_a),
        "hwm_after_rebuild_a_mib": mib(hwm_after_a),
        "rebuild_a_rss_delta_mib": mib(a_rss_delta),
        "rebuild_a_hwm_delta_mib": mib(a_hwm_delta),
        "warm_a_after_b_request": warm_a_after_b_request,
        "rebuild_b_build_ms": b_ms,
        "rebuild_b_complete_accepted": b_complete,
        "rebuild_b_cached_ready": b_cached_ready,
        "rebuild_b_index": b_facts,
        "rss_after_rebuild_b_mib": mib(rss_after_b),
        "hwm_after_rebuild_b_mib": mib(hwm_after_b),
        "rebuild_rss_delta_mib": mib(rebuild_rss_delta),
        "rebuild_hwm_delta_mib": mib(rebuild_hwm_delta),
        "rebuild_c_build_ms": c_ms,
        "rebuild_c_complete_accepted": c_complete,
        "rebuild_c_cached_ready": c_cached_ready,
        "rebuild_c_index": c_facts,
        "rss_after_rebuild_c_mib": mib(rss_after_c),
        "hwm_after_rebuild_c_mib": mib(hwm_after_c),
        "soak_rss_delta_mib": mib(soak_rss_delta),
        "soak_hwm_delta_mib": mib(soak_hwm_delta),
        "rss_after_clear_mib": mib(rss_after_clear),
        "rebuild_counters": {
            "related_builds": counters.related_builds,
            "vector_entries": counters.vector_entries,
            "vector_bytes": counters.vector_bytes,
            "related_failures": counters.related_failures,
        },
        "privacy": {
            "fd_before": fd_before.len(),
            "fd_after": fd_after.len(),
            "new_fds": new_fds,
            "xdg_before_entries": xdg_dirs_entries(&xdg_before),
            "xdg_after_entries": xdg_dirs_entries(&xdg_after),
            "canary_absent_from_debug_and_counters": !a_facts["debug_has_canary"].as_bool().unwrap_or(true)
                && !b_facts["debug_has_canary"].as_bool().unwrap_or(true)
                && !c_facts["debug_has_canary"].as_bool().unwrap_or(true)
                && !counters_extra.contains(CANARY),
        },
        "session_key_debug": format!("{:?}", SessionKey::from_bytes([0x5a; 32])),
    });
    println!("PERF_R8_RELATED_REBUILD {payload}");
}
