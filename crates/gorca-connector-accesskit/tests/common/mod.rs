// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration test harness: a minimal core registrar/actor side for `ChannelSource` sessions.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::single_range_in_vec_init,
    clippy::reversed_empty_ranges,
    clippy::cast_possible_truncation,
    clippy::default_trait_access,
    clippy::assertions_on_constants,
    clippy::too_many_arguments,
    clippy::unused_async,
    clippy::unused_async_trait_impl
)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gorca_connector_accesskit::{
    AccessKitConnector, AccessKitOptions, AccessKitState, ChannelFrame, ChannelIngress,
    ChannelProducer, PeerIdentity, channel_source,
};
use gorca_connector_api::{
    AppChannel, AppControl, BackendError, BackendOp, BackendReply, BackendRequest, Connector,
    ConnectorCtx, RegistrarRequest, ScopeRegistry, registrar_channel, request,
};
use gorca_ingress::{IngressConfig, IngressReceiver};
use gorca_model::{AppId, AppInfo, AppLifecycle, ConnectorId, NodeEvent, ReqId};
use gorca_rt::{BudgetClass, CancellationToken, Clock, Deadline, mpsc};

pub const CID: ConnectorId = ConnectorId(7);

pub struct TestApp {
    pub app: AppId,
    pub initial_info: AppInfo,
    pub ingress: IngressReceiver,
    pub requests: mpsc::Sender<BackendRequest>,
    pub control: mpsc::Receiver<AppControl>,
}

pub struct Harness {
    pub shutdown: CancellationToken,
    pub state: AccessKitState,
    pub apps: Arc<Mutex<HashMap<AppId, TestApp>>>,
    pub live: Arc<Mutex<HashSet<AppId>>>,
    pending: Arc<Mutex<HashMap<AppId, VecDeque<AppControl>>>>,
    pub ingress: Option<ChannelIngress>,
    pub registrar: gorca_connector_api::AppRegistrar,
    pub serial: AtomicU64,
    connector: Option<tokio::task::JoinHandle<Result<(), gorca_connector_api::ConnectorError>>>,
    core: tokio::task::JoinHandle<()>,
}

impl Harness {
    pub async fn channel() -> Harness {
        let (source, ingress) = channel_source();
        let opts = AccessKitOptions::channel(source);
        Harness::start(opts, Some(ingress), AccessKitState::default()).await
    }

    pub async fn unix(socket: std::path::PathBuf) -> Harness {
        let opts = AccessKitOptions::unix(socket);
        Harness::start(opts, None, AccessKitState::default()).await
    }

    pub async fn start(
        opts: AccessKitOptions,
        ingress: Option<ChannelIngress>,
        state: AccessKitState,
    ) -> Harness {
        let shutdown = CancellationToken::new();
        let (registry, mut reg_rx) = registrar_channel(CID, 64);
        let harness_registry = registry.clone();
        let apps: Arc<Mutex<HashMap<AppId, TestApp>>> = Arc::new(Mutex::new(HashMap::new()));
        let live: Arc<Mutex<HashSet<AppId>>> = Arc::new(Mutex::new(HashSet::new()));
        let core_apps = Arc::clone(&apps);
        let core_live = Arc::clone(&live);
        let core_shutdown = shutdown.clone();
        let core = tokio::spawn(async move {
            let mut table = ScopeRegistry::unbounded();
            loop {
                tokio::select! {
                    biased;
                    () = core_shutdown.cancelled() => break,
                    req = reg_rx.recv() => {
                        let Some(req) = req else { break };
                        match req {
                            RegistrarRequest::Announce {
                                scope,
                                info,
                                identity,
                                reply,
                            } => {
                                let ch = table
                                    .register(
                                        CID,
                                        scope,
                                        &info,
                                        &identity,
                                        IngressConfig::default(),
                                    )
                                    .expect("register scope")
                                    .channel;
                                let AppChannel { port, ingress, requests, control } = ch;
                                let app = port.app;
                                core_apps
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .insert(app, TestApp {
                                        app,
                                        initial_info: info,
                                        ingress,
                                        requests,
                                        control,
                                    });
                                core_live
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .insert(app);
                                let _ = reply.send(Ok(port));
                            }
                            RegistrarRequest::Retire { app } => {
                                table.retire(app);
                                core_live
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .remove(&app);
                            }
                        }
                    }
                }
            }
        });
        let connector_state = state.clone();
        let ctx = ConnectorCtx {
            id: CID,
            registry,
            shutdown: shutdown.clone(),
            clock: Clock::System,
        };
        let connector =
            tokio::spawn(Box::new(AccessKitConnector::with_state(opts, connector_state)).run(ctx));
        Harness {
            shutdown,
            state,
            apps,
            live,
            pending: Arc::new(Mutex::new(HashMap::new())),
            ingress,
            registrar: harness_registry,
            serial: AtomicU64::new(0),
            connector: Some(connector),
            core,
        }
    }

    pub async fn connect(&self, peer: PeerIdentity) -> ChannelProducer {
        self.ingress
            .as_ref()
            .expect("channel harness")
            .connect(peer)
            .await
            .expect("connect")
    }

    pub fn next_id(&self) -> ReqId {
        ReqId(self.serial.fetch_add(1, Ordering::Relaxed) + 1)
    }

    pub fn app_ids(&self) -> Vec<AppId> {
        let mut ids: Vec<AppId> = self
            .live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .copied()
            .collect();
        ids.sort();
        ids
    }

    pub fn contains_app(&self, app: AppId) -> bool {
        self.live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&app)
    }

    pub async fn wait_app(&self, timeout: Duration) -> AppId {
        let start = std::time::Instant::now();
        loop {
            let ids = self.app_ids();
            if let Some(app) = ids.first() {
                return *app;
            }
            assert!(
                start.elapsed() < timeout,
                "no application announced within {timeout:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub async fn wait_app_except(&self, old: AppId, timeout: Duration) -> AppId {
        let start = std::time::Instant::now();
        loop {
            if let Some(app) = self.app_ids().into_iter().find(|a| *a != old) {
                return app;
            }
            assert!(
                start.elapsed() < timeout,
                "no new application within {timeout:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Simulate core-side retirement/preemption: the table entry goes and the core half drops,
    /// closing the session's request channel (the session must re-announce).
    pub async fn retire_from_core(&self, app: AppId) {
        self.registrar.retire(app).expect("retire request");
        let start = std::time::Instant::now();
        while self.contains_app(app) {
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "core did not retire the app"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let dropped = self
            .apps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&app);
        drop(dropped);
    }

    pub async fn wait_app_count(&self, n: usize, timeout: Duration) -> Vec<AppId> {
        let start = std::time::Instant::now();
        loop {
            let ids = self.app_ids();
            if ids.len() >= n {
                return ids;
            }
            assert!(
                start.elapsed() < timeout,
                "expected {n} apps, have {ids:?} within {timeout:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub async fn wait_gone(&self, app: AppId, timeout: Duration) {
        let start = std::time::Instant::now();
        while self.contains_app(app) {
            assert!(
                start.elapsed() < timeout,
                "app {app:?} was not retired within {timeout:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub fn events(&self, app: AppId) -> Vec<NodeEvent> {
        let mut apps = self.apps.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(a) = apps.get_mut(&app) else {
            return Vec::new();
        };
        a.ingress.drain().events
    }

    fn pop_control(&self, app: AppId) -> Option<AppControl> {
        if let Some(q) = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&app)
            && let Some(c) = q.pop_front()
        {
            return Some(c);
        }
        let mut apps = self.apps.lock().unwrap_or_else(PoisonError::into_inner);
        apps.get_mut(&app)?.control.try_recv().ok()
    }

    fn push_front_pending(&self, app: AppId, mut items: Vec<AppControl>) {
        if items.is_empty() {
            return;
        }
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let q = pending.entry(app).or_default();
        while let Some(c) = items.pop() {
            q.push_front(c);
        }
    }

    pub fn control(&self, app: AppId) -> Vec<AppControl> {
        let mut out = Vec::new();
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(q) = pending.get_mut(&app) {
            out.extend(q.drain(..));
        }
        drop(pending);
        let mut apps = self.apps.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(a) = apps.get_mut(&app) else {
            return out;
        };
        while let Ok(c) = a.control.try_recv() {
            out.push(c);
        }
        out
    }

    pub fn snapshots(&self, app: AppId) -> Vec<Arc<gorca_model::NodeSnapshot>> {
        let mut out = Vec::new();
        for c in self.control(app) {
            if let AppControl::Snapshot(batch) = c {
                out.extend(batch.nodes);
            }
        }
        out
    }

    pub fn lifecycle(&self, app: AppId) -> Vec<AppLifecycle> {
        self.control(app)
            .into_iter()
            .filter_map(|c| match c {
                AppControl::Lifecycle(l) => Some(l),
                AppControl::Snapshot(_) => None,
            })
            .collect()
    }

    pub async fn wait_appeared(
        &self,
        app: AppId,
        timeout: Duration,
    ) -> (AppInfo, Vec<AppLifecycle>) {
        let start = std::time::Instant::now();
        let mut prefix = Vec::new();
        loop {
            while let Some(c) = self.pop_control(app) {
                match c {
                    AppControl::Lifecycle(AppLifecycle::Appeared(info)) => {
                        self.push_front_pending(app, prefix);
                        return (info.clone(), vec![AppLifecycle::Appeared(info)]);
                    }
                    other => prefix.push(other),
                }
            }
            assert!(
                start.elapsed() < timeout,
                "Appeared did not arrive within {timeout:?}; seen {prefix:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub async fn wait_events<F>(&self, app: AppId, timeout: Duration, mut done: F) -> Vec<NodeEvent>
    where
        F: FnMut(&[NodeEvent]) -> bool,
    {
        let start = std::time::Instant::now();
        let mut all = Vec::new();
        loop {
            all.extend(self.events(app));
            if done(&all) {
                return all;
            }
            assert!(
                start.elapsed() < timeout,
                "events not seen within {timeout:?}: {all:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub async fn wait_snapshots<F>(
        &self,
        app: AppId,
        timeout: Duration,
        mut done: F,
    ) -> Vec<Arc<gorca_model::NodeSnapshot>>
    where
        F: FnMut(&[Arc<gorca_model::NodeSnapshot>]) -> bool,
    {
        let start = std::time::Instant::now();
        let mut all = Vec::new();
        loop {
            all.extend(self.snapshots(app));
            if done(&all) {
                return all;
            }
            assert!(
                start.elapsed() < timeout,
                "snapshots not seen within {timeout:?}: {all:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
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

    pub async fn request(
        &self,
        app: AppId,
        op: BackendOp,
        deadline_ms: u64,
    ) -> Result<BackendReply, BackendError> {
        let tx = self.request_tx(app);
        let deadline = Deadline::after(&Clock::System, Duration::from_millis(deadline_ms));
        request(&tx, self.next_id(), BudgetClass::Interactive, op, deadline).await
    }

    pub async fn stop(mut self) {
        self.shutdown.cancel();
        if let Some(h) = self.connector.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), h).await;
        }
        self.core.abort();
    }
}

/// A default verified same-uid peer with executable evidence.
pub fn verified_peer() -> PeerIdentity {
    PeerIdentity::verified_exe(4242, 99, "demo", "/usr/bin/demo")
}

/// Send Hello and wait for the registrar to see the app.
pub async fn hello(h: &Harness, p: &ChannelProducer, name: &str, toolkit: &str) -> AppId {
    p.send(ChannelFrame::Hello(gorca_connector_accesskit::Hello::new(
        Some(name),
        Some(toolkit),
    )))
    .await
    .expect("send hello");
    h.wait_app(Duration::from_secs(2)).await
}
