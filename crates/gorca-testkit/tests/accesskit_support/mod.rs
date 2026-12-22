// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared helpers for the testkit AccessKit acceptance tests (0.5d).
//!
//! The in-process producer here drives the same sanitized contract-v1 fixtures as
//! `gorca_testkit::accesskit::SocketProducer`, decoded through the connector's public protocol
//! codec into `ChannelFrame`s. The core rig starts a real `Core` plus the real
//! `AccessKitConnector` over `ChannelSource`, and optionally a `ScriptedConnector` standing in
//! for the AT-SPI connector with the same verified process identity.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods,
    clippy::too_many_arguments
)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gorca_connector_accesskit::{
    AccessKitConnector, AccessKitOptions, AccessKitState, ChannelFrame, ChannelIngress,
    ChannelProducer, Close, Hello, PeerIdentity, channel_source,
};
use gorca_connector_api::{
    AppChannel, AppIdentity, AppRegistrar, BackendError, BackendOp, BackendReply, BackendRequest,
    Connector, ConnectorCaps, ConnectorCtx, ConnectorError, ProcessIdentity, RegistrarRequest,
    SourcePreference, request,
};
use gorca_core::representation::{ReprRequest, RepresentationRuntime};
use gorca_core::{
    Core, CoreConfig, CoreError, CoreStats, MirrorDirectory, PresentLog, PresentationSink,
    ReaderSenders, SpeechOut,
};
use gorca_model::{
    AppId, AppInfo, ConnectorId, ConnectorKind, EditQuirks, Lookup, NodeEvent, NodeKey,
    NodeSnapshot, ReqId, TextUnit, Utterance, WebEngine,
};
use gorca_rt::mpsc as rt_mpsc;
use gorca_rt::{BudgetClass, CancellationToken, Clock, Deadline, mpsc};
use gorca_sem_accesskit::{Limits, TreeUpdate};
use serde_json::Value;

/// Decode a sanitized fixture JSON value with the connector's public contract decoder.
pub fn decode_update(value: &Value) -> TreeUpdate {
    let bytes = serde_json::to_vec(value).expect("fixture json");
    gorca_connector_accesskit::protocol::decode_update(&bytes, &Limits::default())
        .unwrap_or_else(|e| panic!("fixture must decode: {e}"))
}

/// In-process producer over `ChannelSource` (the same fixture bytes as the socket producer).
pub struct InProcessProducer {
    inner: ChannelProducer,
}

impl InProcessProducer {
    pub async fn connect(ingress: &ChannelIngress, peer: PeerIdentity) -> Self {
        Self {
            inner: ingress.connect(peer).await.expect("connect"),
        }
    }

    pub async fn hello(&self, app_name: Option<&str>, toolkit: Option<&str>) {
        self.inner
            .send(ChannelFrame::Hello(Hello::new(app_name, toolkit)))
            .await
            .expect("hello");
    }

    pub async fn update(&self, fixture: &Value) {
        self.inner
            .send(ChannelFrame::Update(Box::new(decode_update(fixture))))
            .await
            .expect("update");
    }

    /// Like [`Self::update`] but tolerates the session having already closed (for cases where
    /// the Hello claim itself is refused before the follow-up update is processed).
    pub async fn try_update(&self, fixture: &Value) -> bool {
        self.inner
            .send(ChannelFrame::Update(Box::new(decode_update(fixture))))
            .await
            .is_ok()
    }

    /// Send an arbitrary decoded update (for invalid-tree scenarios).
    pub async fn update_decoded(&self, update: TreeUpdate) {
        self.inner
            .send(ChannelFrame::Update(Box::new(update)))
            .await
            .expect("update");
    }

    pub async fn close(&self) {
        let _ = self.inner.send(ChannelFrame::Close(Close::default())).await;
    }

    pub fn try_recv_action(&mut self) -> Option<gorca_connector_accesskit::ActionFrame> {
        self.inner.try_recv_action()
    }

    pub async fn recv_action(&mut self) -> Option<gorca_connector_accesskit::ActionFrame> {
        self.inner.recv_action().await
    }
}

/// Speech recordings of the core rig.
#[derive(Debug, Default)]
pub struct RecordingSpeech {
    utterances: Mutex<Vec<Utterance>>,
    texts: Mutex<Vec<String>>,
    events: Mutex<Vec<(Instant, String)>>,
}

impl RecordingSpeech {
    pub fn texts(&self) -> Vec<String> {
        self.texts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn utterances(&self) -> Vec<Utterance> {
        self.utterances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn events(&self) -> Vec<(Instant, String)> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl SpeechOut for RecordingSpeech {
    fn submit(&self, u: Utterance) {
        let text = u
            .segments
            .iter()
            .map(|s| &*s.text)
            .collect::<Vec<_>>()
            .join(" ");
        self.texts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(text.clone());
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((Instant::now(), text));
        self.utterances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(u);
    }

    fn notify_epoch(&self) {}
}

/// Presentation sink records (text, secret) in order.
#[derive(Debug, Default)]
pub struct RecordingPresentation {
    records: Mutex<Vec<(String, bool)>>,
}

impl RecordingPresentation {
    pub fn records(&self) -> Vec<(String, bool)> {
        self.records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl PresentationSink for RecordingPresentation {
    fn record(&self, text: &str, secret: bool) {
        self.records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((text.to_owned(), secret));
    }
}

/// A core + AccessKit connector test rig. The AT-SPI registrar is available for a
/// `ScriptedConnector` stand-in or for direct `announce` calls.
pub struct CoreRig {
    pub shutdown: CancellationToken,
    pub stats: Arc<CoreStats>,
    pub mirrors: Arc<MirrorDirectory>,
    pub speech: Arc<RecordingSpeech>,
    pub presented: Arc<RecordingPresentation>,
    pub reg_atspi: AppRegistrar,
    pub reg_ak: AppRegistrar,
    pub core: tokio::task::JoinHandle<Result<(), CoreError>>,
    pub connector: Option<tokio::task::JoinHandle<Result<(), ConnectorError>>>,
    pub senders: ReaderSenders,
    pub settings: Arc<arc_swap::ArcSwap<gorca_config::Settings>>,
}

impl CoreRig {
    pub fn new(
        preference: SourcePreference,
        accesskit_source: bool,
        present_log: Option<Arc<PresentLog>>,
    ) -> Self {
        Self::build(preference, accesskit_source, present_log, None, None)
    }

    /// Core rig with the representation runtime (and its worker rx) wired before `Core::run`,
    /// optionally routing braille through `braille`.
    pub fn new_with_representation(
        preference: SourcePreference,
        accesskit_source: bool,
        present_log: Option<Arc<PresentLog>>,
        representation: RepresentationRuntime,
        repr_rx: Option<rt_mpsc::Receiver<ReprRequest>>,
        braille: Option<Arc<dyn gorca_output_api::BrailleOut>>,
    ) -> Self {
        Self::build(
            preference,
            accesskit_source,
            present_log,
            Some((representation, repr_rx)),
            braille,
        )
    }

    fn build(
        preference: SourcePreference,
        accesskit_source: bool,
        present_log: Option<Arc<PresentLog>>,
        representation: Option<(
            RepresentationRuntime,
            Option<rt_mpsc::Receiver<ReprRequest>>,
        )>,
        braille: Option<Arc<dyn gorca_output_api::BrailleOut>>,
    ) -> Self {
        let speech = Arc::new(RecordingSpeech::default());
        let presented = Arc::new(RecordingPresentation::default());
        let mut core = Core::new(CoreConfig {
            source_preference: preference,
            ..CoreConfig::default()
        })
        .with_speech(Arc::clone(&speech) as Arc<dyn SpeechOut>)
        .with_presentation_sink(Arc::clone(&presented) as Arc<dyn PresentationSink>)
        .with_sources(gorca_core::SourceDirectory::with_sources(accesskit_source));
        if let Some((runtime, rx)) = representation {
            core = core.with_representation(runtime, rx);
        }
        if let Some(out) = braille {
            core = core.with_braille(out);
        }
        if let Some(log) = present_log {
            core = core.with_present_log(log);
        }
        let reg_atspi = core.connector_registrar(ConnectorId(1));
        let reg_ak = core.connector_registrar(ConnectorId(2));
        let stats = core.stats();
        let mirrors = core.mirrors();
        let senders = core.reader_senders();
        let settings = core.settings_cell();
        let shutdown = CancellationToken::new();
        let core = tokio::spawn(core.run(shutdown.clone()));
        Self {
            shutdown,
            stats,
            mirrors,
            speech,
            presented,
            reg_atspi,
            reg_ak,
            core,
            connector: None,
            senders,
            settings,
        }
    }

    /// Spawn the real AccessKit connector over an in-process channel.
    pub fn spawn_channel(&mut self) -> (ChannelIngress, AccessKitState) {
        let (source, ingress) = channel_source();
        let state = AccessKitState::default();
        let ctx = ConnectorCtx {
            id: ConnectorId(2),
            registry: self.reg_ak.clone(),
            shutdown: self.shutdown.clone(),
            clock: Clock::System,
        };
        let task = tokio::spawn(
            Box::new(AccessKitConnector::with_state(
                AccessKitOptions::channel(source),
                state.clone(),
            ))
            .run(ctx),
        );
        self.connector = Some(task);
        (ingress, state)
    }

    /// Spawn the real AccessKit connector over its AF_UNIX socket.
    pub fn spawn_unix(&mut self, socket: PathBuf) -> AccessKitState {
        let state = AccessKitState::default();
        let ctx = ConnectorCtx {
            id: ConnectorId(2),
            registry: self.reg_ak.clone(),
            shutdown: self.shutdown.clone(),
            clock: Clock::System,
        };
        let task = tokio::spawn(
            Box::new(AccessKitConnector::with_state(
                AccessKitOptions::unix(socket),
                state.clone(),
            ))
            .run(ctx),
        );
        self.connector = Some(task);
        state
    }

    pub async fn stop(mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.connector.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("connector stopped");
        }
        let res = tokio::time::timeout(Duration::from_secs(10), self.core)
            .await
            .expect("core stopped");
        assert!(res.is_ok(), "core task panicked: {res:?}");
    }

    /// Wait until exactly one app exists and its owner is `kind`.
    pub async fn wait_owner(&self, kind: ConnectorKind, timeout: Duration) -> AppId {
        wait_until(timeout, || {
            let ids = self.mirrors.app_ids();
            ids.len() == 1 && self.mirrors.connector_kind(ids[0]) == Some(kind)
        })
        .await;
        self.mirrors.app_ids()[0]
    }

    /// Wait until no application is live in the core.
    pub async fn wait_empty(&self, timeout: Duration) {
        wait_until(timeout, || self.mirrors.is_empty()).await;
    }

    /// Wait until at least `n` utterances were recorded.
    pub async fn wait_texts(&self, n: usize, timeout: Duration) -> Vec<String> {
        let start = Instant::now();
        loop {
            let t = self.speech.texts();
            if t.len() >= n || start.elapsed() >= timeout {
                return t;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// Find a live node snapshot by its accessible name, scanning the small test tree.
    pub fn find_node(&self, app: AppId, name: &str) -> Option<(NodeKey, Arc<NodeSnapshot>)> {
        for local in 0..64u64 {
            let key = NodeKey {
                app,
                local: gorca_model::LocalId(local),
            };
            if let Lookup::Hit(v) = self.mirrors.view(key)
                && v.snap.name().as_deref() == Some(name)
            {
                return Some((key, Arc::clone(&v.snap)));
            }
        }
        None
    }
}

/// Poll `cond` until it holds or `timeout` elapses (panics on timeout).
pub async fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(
            start.elapsed() < timeout,
            "condition not reached in {timeout:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A minimal model `AppInfo` for registrar-based tests.
#[must_use]
pub fn app_info(kind: ConnectorKind, name: &str, web: WebEngine) -> AppInfo {
    AppInfo {
        toolkit: Arc::from("gtk4"),
        app_name: Arc::from(name),
        pid: Some(4242),
        connector_kind: kind,
        verified_shell: false,
        dump_complete: false,
        exe: None,
        evidence: Box::default(),
        same_uid: true,
        text_unit: TextUnit::Scalar,
        text_insert_slack: 0,
        edit_quirks: EditQuirks::default(),
        page_events_settle_ms: 0,
        web_engine: web,
        root: None,
        sem_tables: None,
    }
}

/// A verified same-uid identity.
#[must_use]
pub fn verified(pid: u32, start: u64, caps: ConnectorCaps) -> AppIdentity {
    AppIdentity {
        process: Some(ProcessIdentity { pid, start }),
        caps,
    }
}

#[must_use]
pub fn atspi_caps() -> ConnectorCaps {
    ConnectorCaps::PRIVATE_WINDOW_DETECTION
}

#[must_use]
pub fn deadline(ms: u64) -> Deadline {
    Deadline::after(&Clock::System, Duration::from_millis(ms))
}

/// A minimal core-side registrar for connector conformance/latency tests: registers every
/// announce in `ScopeRegistry`, keeps the app's request sender, and drains the app's ingress and
/// control receiver so the connector never sees backpressure from an unconsumed queue.
pub struct RegistrarHarness {
    pub shutdown: CancellationToken,
    pub state: AccessKitState,
    pub apps: Arc<Mutex<HashMap<AppId, AppEntry>>>,
    pub ingress: Option<ChannelIngress>,
    pub connector: tokio::task::JoinHandle<Result<(), ConnectorError>>,
    core: tokio::task::JoinHandle<()>,
}

pub struct AppEntry {
    pub requests: mpsc::Sender<BackendRequest>,
    events: Arc<Mutex<Vec<NodeEvent>>>,
    snapshots: Arc<Mutex<Vec<Arc<NodeSnapshot>>>>,
    ingress_stats: Arc<Mutex<gorca_ingress::IngressStats>>,
}

impl AppEntry {
    pub fn events(&self) -> Vec<NodeEvent> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn snapshots(&self) -> Vec<Arc<NodeSnapshot>> {
        self.snapshots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Accumulated ingress counters across all drains (pushed, coalesced, dirtied, dropped).
    pub fn ingress_stats(&self) -> gorca_ingress::IngressStats {
        *self
            .ingress_stats
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl RegistrarHarness {
    pub fn channel(preference: SourcePreference) -> Self {
        let (source, ingress) = channel_source();
        Self::start(AccessKitOptions::channel(source), Some(ingress), preference)
    }

    pub fn unix(socket: PathBuf, preference: SourcePreference) -> Self {
        Self::start(AccessKitOptions::unix(socket), None, preference)
    }

    fn start(
        opts: AccessKitOptions,
        ingress: Option<ChannelIngress>,
        preference: SourcePreference,
    ) -> Self {
        let shutdown = CancellationToken::new();
        let (registry, mut reg_rx) = gorca_connector_api::registrar_channel(ConnectorId(2), 64);
        let apps: Arc<Mutex<HashMap<AppId, AppEntry>>> = Arc::new(Mutex::new(HashMap::new()));
        let core_apps = Arc::clone(&apps);
        let core_shutdown = shutdown.clone();
        let mut drainers = Vec::new();
        let core = tokio::spawn(async move {
            let mut table = gorca_connector_api::ScopeRegistry::unbounded_with(preference);
            loop {
                tokio::select! {
                    biased;
                    () = core_shutdown.cancelled() => break,
                    req = reg_rx.recv() => {
                        let Some(req) = req else { break };
                        match req {
                            RegistrarRequest::Announce { scope, info, identity, reply } => {
                                match table.register(
                                    ConnectorId(2),
                                    scope,
                                    &info,
                                    &identity,
                                    gorca_ingress::IngressConfig::default(),
                                ) {
                                    Ok(registered) => {
                                        let AppChannel { port, ingress, requests, mut control } =
                                            registered.channel;
                                        let app = port.app;
                                        let events = Arc::new(Mutex::new(Vec::new()));
                                        let snapshots = Arc::new(Mutex::new(Vec::new()));
                                        let ingress_stats = Arc::new(Mutex::new(
                                            gorca_ingress::IngressStats::default(),
                                        ));
                                        let ev = Arc::clone(&events);
                                        let sn = Arc::clone(&snapshots);
                                        let st = Arc::clone(&ingress_stats);
                                        drainers.push(tokio::spawn(async move {
                                            loop {
                                                tokio::select! {
                                                    () = tokio::time::sleep(Duration::from_millis(1)) => {
                                                        let drained = ingress.drain();
                                                        {
                                                            let mut total = st
                                                                .lock()
                                                                .unwrap_or_else(PoisonError::into_inner);
                                                            total.pushed = total.pushed.saturating_add(drained.stats.pushed);
                                                            total.coalesced = total.coalesced.saturating_add(drained.stats.coalesced);
                                                            total.dirtied = total.dirtied.saturating_add(drained.stats.dirtied);
                                                            total.announcements_dropped = total
                                                                .announcements_dropped
                                                                .saturating_add(drained.stats.announcements_dropped);
                                                            total.focus_sequence = total
                                                                .focus_sequence
                                                                .saturating_add(drained.stats.focus_sequence);
                                                            total.flooded |= drained.stats.flooded;
                                                        }
                                                        if !drained.events.is_empty() {
                                                            ev.lock()
                                                                .unwrap_or_else(PoisonError::into_inner)
                                                                .extend(drained.events);
                                                        }
                                                        while let Ok(msg) = control.try_recv() {
                                                            if let gorca_connector_api::AppControl::Snapshot(batch) = msg {
                                                                sn.lock()
                                                                    .unwrap_or_else(PoisonError::into_inner)
                                                                    .extend(batch.nodes);
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }));
                                        core_apps.lock().unwrap_or_else(PoisonError::into_inner).insert(
                                            app,
                                            AppEntry { requests, events, snapshots, ingress_stats },
                                        );
                                        let _ = reply.send(Ok(port));
                                    }
                                    Err(e) => {
                                        let _ = reply.send(Err(e));
                                    }
                                }
                            }
                            RegistrarRequest::Retire { app } => {
                                table.retire(app);
                                core_apps
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .remove(&app);
                            }
                        }
                    }
                }
            }
            for d in drainers {
                d.abort();
            }
        });
        let ctx = ConnectorCtx {
            id: ConnectorId(2),
            registry,
            shutdown: shutdown.clone(),
            clock: Clock::System,
        };
        let state = AccessKitState::default();
        let connector =
            tokio::spawn(Box::new(AccessKitConnector::with_state(opts, state.clone())).run(ctx));
        Self {
            shutdown,
            state,
            apps,
            ingress,
            connector,
            core,
        }
    }

    pub fn app_ids(&self) -> Vec<AppId> {
        let mut ids: Vec<AppId> = self
            .apps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .copied()
            .collect();
        ids.sort();
        ids
    }

    pub async fn wait_app(&self, timeout: Duration) -> AppId {
        wait_until(timeout, || !self.app_ids().is_empty()).await;
        self.app_ids()[0]
    }

    pub fn request_tx(&self, app: AppId) -> mpsc::Sender<BackendRequest> {
        self.apps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&app)
            .expect("app")
            .requests
            .clone()
    }

    /// Send one backend request with a deadline (ms).
    pub async fn request(
        &self,
        app: AppId,
        op: BackendOp,
        deadline_ms: u64,
    ) -> Result<BackendReply, BackendError> {
        let tx = self.request_tx(app);
        request(
            &tx,
            ReqId(0),
            BudgetClass::Interactive,
            op,
            deadline(deadline_ms),
        )
        .await
    }

    pub async fn stop(self) {
        self.shutdown.cancel();
        let _ = self.connector.await;
        let _ = self.core.await;
    }
}
