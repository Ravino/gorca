// SPDX-License-Identifier: GPL-3.0-or-later
//! Regression probes for Block 8 round-3 secrets findings:
//! - R3-1: a cold direct Focus fetch inside an X-6 prompt subtree must arrive at the presentation
//!   layer with the secret mark;
//! - R3-2: an unresolved connector placeholder is fail-closed before `Appeared(info)`, and a
//!   live denylist reload marks an already-running application and its existing mirror tree.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods
)]

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gorca_connector_api::{
    AppPort, BackendError, BackendOp, BackendReply, Connector, ConnectorCtx, ConnectorError,
    ScopeKey,
};
use gorca_core::{Core, CoreConfig, MirrorDirectory, PresentationSink, SpeechOut};
use gorca_model::sem::SemFlags;
use gorca_model::{
    AppId, AppInfo, AppLifecycle, ConnectorId, ConnectorKind, EditQuirks, Freshness, LocalId,
    NodeEvent, NodeKey, NodeSnapshot, PropMask, Role, SnapshotBatch, StateSet, TextUnit, Utterance,
    WebEngine,
};
use gorca_rt::{BoxFuture, BudgetClass, CancellationToken, Clock, Deadline, TaskSet, mpsc};

#[derive(Debug, Default)]
struct SpeechRecording(Mutex<Vec<String>>);
impl SpeechRecording {
    fn texts(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
impl SpeechOut for SpeechRecording {
    fn submit(&self, u: Utterance) {
        let text = u
            .segments
            .iter()
            .map(|s| &*s.text)
            .collect::<Vec<_>>()
            .join(" ");
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(text);
    }
    fn notify_epoch(&self) {}
}

#[derive(Debug, Default)]
struct PresentationRecording(Mutex<Vec<(String, bool)>>);
impl PresentationRecording {
    fn records(&self) -> Vec<(String, bool)> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
impl PresentationSink for PresentationRecording {
    fn record(&self, text: &str, secret: bool) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((text.to_owned(), secret));
    }
}

#[derive(Clone)]
struct TestNode {
    id: u64,
    parent: Option<u64>,
    role: Role,
    states: StateSet,
    name: String,
}

fn node(id: u64, parent: Option<u64>, role: Role, states: StateSet, name: &str) -> TestNode {
    TestNode {
        id,
        parent,
        role,
        states,
        name: name.to_owned(),
    }
}

fn app_info(name: &str, toolkit: &str, exe: Option<&str>, shell: bool) -> AppInfo {
    AppInfo {
        toolkit: Arc::from(toolkit),
        app_name: Arc::from(name),
        pid: None,
        connector_kind: ConnectorKind::Fake,
        verified_shell: shell,
        dump_complete: true,
        exe: exe.map(Arc::from),
        evidence: Box::default(),
        same_uid: true,
        text_unit: TextUnit::Scalar,
        text_insert_slack: 0,
        edit_quirks: EditQuirks::default(),
        page_events_settle_ms: 0,
        web_engine: WebEngine::None,
        root: None,
        sem_tables: None,
    }
}

fn snap_of(app: AppId, n: &TestNode) -> Arc<NodeSnapshot> {
    let key = NodeKey {
        app,
        local: LocalId(n.id),
    };
    let parent = n.parent.map(|p| NodeKey {
        app,
        local: LocalId(p),
    });
    Arc::new(
        NodeSnapshot::new(key, Freshness::Fresh { at: Instant::now() })
            .with_name(Some(Arc::from(n.name.as_str())))
            .with_parent(parent)
            .with_have(
                PropMask::PRESENT
                    | PropMask::NAME
                    | PropMask::ROLE
                    | PropMask::STATES
                    | PropMask::PARENT,
            )
            .with_test_source(n.role, n.states | StateSet::SHOWING | StateSet::VISIBLE),
    )
}

fn reply_for(app: AppId, nodes: &[TestNode], op: &BackendOp) -> Result<BackendReply, BackendError> {
    let find = |id: u64| nodes.iter().find(|n| n.id == id);
    match op {
        BackendOp::Fetch { node, .. } => find(node.local.0)
            .map(|n| BackendReply::Node(snap_of(app, n)))
            .ok_or(BackendError::Gone),
        BackendOp::Ancestry {
            node, max_depth, ..
        } => {
            let mut out = Vec::new();
            let mut cur = find(node.local.0);
            for _ in 0..=usize::from(*max_depth) {
                let Some(n) = cur else { break };
                out.push(snap_of(app, n));
                cur = n.parent.and_then(find);
            }
            Ok(BackendReply::Subtree(SnapshotBatch::new(out)))
        }
        BackendOp::ChildSnapshots { node, range, .. } => {
            let kids: Vec<_> = nodes
                .iter()
                .filter(|n| n.parent == Some(node.local.0))
                .skip(range.start as usize)
                .take(range.end.saturating_sub(range.start) as usize)
                .map(|n| snap_of(app, n))
                .collect();
            Ok(BackendReply::Subtree(SnapshotBatch::new(kids)))
        }
        BackendOp::Siblings {
            parent,
            node,
            before,
            after,
            ..
        } => {
            let kids: Vec<_> = nodes
                .iter()
                .filter(|n| n.parent == Some(parent.local.0))
                .collect();
            let idx = kids.iter().position(|n| n.id == node.local.0).unwrap_or(0);
            let start = idx.saturating_sub(*before as usize);
            let end = (idx + 1 + *after as usize).min(kids.len());
            let out: Vec<_> = kids[start..end].iter().map(|n| snap_of(app, n)).collect();
            Ok(BackendReply::Subtree(SnapshotBatch::new(out)))
        }
        BackendOp::Subtree { root, max_nodes } => {
            let mut out = Vec::new();
            let mut stack = vec![root.local.0];
            let mut truncated = false;
            while let Some(id) = stack.pop() {
                if out.len() >= *max_nodes as usize {
                    truncated = true;
                    break;
                }
                if let Some(n) = find(id) {
                    out.push(snap_of(app, n));
                    for k in nodes.iter().filter(|n| n.parent == Some(id)) {
                        stack.push(k.id);
                    }
                }
            }
            let mut b = SnapshotBatch::new(out);
            b.truncated = truncated;
            Ok(BackendReply::Subtree(b))
        }
        BackendOp::CacheDump { max_nodes } => {
            let out: Vec<_> = nodes
                .iter()
                .take(*max_nodes as usize)
                .map(|n| snap_of(app, n))
                .collect();
            Ok(BackendReply::Subtree(SnapshotBatch::new(out)))
        }
        BackendOp::Probe => Ok(BackendReply::ActionDone),
        _ => Err(BackendError::NotSupported),
    }
}

#[derive(Clone)]
struct TestApp {
    scope: String,
    announce: AppInfo,
    /// Sent immediately after announce; `None` leaves the placeholder unresolved until the test
    /// explicitly announces the real identity.
    appeared: Option<AppInfo>,
    push: Vec<TestNode>,
    /// Nodes served by Fetch even though they are not in the initial push (a cold fetch).
    fetch_only: Vec<TestNode>,
}

type AppEntry = (AppId, Arc<AppPort>);

#[derive(Clone, Default)]
struct TestHandle {
    apps: Arc<Mutex<std::collections::HashMap<String, AppEntry>>>,
    ready: Arc<tokio::sync::Notify>,
}

impl TestHandle {
    async fn wait_app(&self, scope: &str) -> AppId {
        loop {
            let notified = self.ready.notified();
            if let Some((app, _)) = self
                .apps
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(scope)
                .cloned()
            {
                return app;
            }
            notified.await;
        }
    }

    fn key(&self, scope: &str, local: u64) -> NodeKey {
        let app = self
            .apps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .map(|(app, _)| *app)
            .expect("scope announced");
        NodeKey {
            app,
            local: LocalId(local),
        }
    }

    fn focus(&self, scope: &str, local: u64) {
        let node = self.key(scope, local);
        let port = self
            .apps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .map(|(_, port)| Arc::clone(port))
            .expect("scope announced");
        port.push(NodeEvent::FocusChanged { node });
    }

    fn appeared(&self, scope: &str, info: AppInfo) {
        let port = self
            .apps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .map(|(_, port)| Arc::clone(port))
            .expect("scope announced");
        let _ = port.lifecycle(AppLifecycle::Appeared(info));
    }
}

struct TestConnector {
    apps: Vec<TestApp>,
    handle: TestHandle,
}

impl Connector for TestConnector {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::Fake
    }
    fn run(self: Box<Self>, ctx: ConnectorCtx) -> BoxFuture<'static, Result<(), ConnectorError>> {
        Box::pin(async move {
            let mut tasks = TaskSet::new(ctx.shutdown.child_token());
            for app in self.apps {
                let scope = app.scope.clone();
                let info = app.announce.clone();
                let deadline = Deadline::for_class(&ctx.clock, BudgetClass::Startup);
                let mut port = ctx
                    .registry
                    .announce(
                        ScopeKey(Arc::from(scope.as_str())),
                        info.clone(),
                        gorca_connector_api::AppIdentity::default(),
                        deadline,
                    )
                    .await
                    .map_err(|e| ConnectorError::Startup(e.to_string()))?;
                let (_tx, closed) = mpsc::channel(1);
                let mut requests = std::mem::replace(&mut port.requests, closed);
                let app_id = port.app;
                let port = Arc::new(port);
                if let Some(real) = app.appeared {
                    let _ = port.lifecycle(AppLifecycle::Appeared(real));
                }
                let push: Vec<_> = app.push.iter().map(|n| snap_of(app_id, n)).collect();
                let _ = port.push_snapshot(SnapshotBatch::new(push));
                let mut nodes = app.push.clone();
                nodes.extend(app.fetch_only.iter().cloned());
                self.handle
                    .apps
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(scope.clone(), (app_id, Arc::clone(&port)));
                self.handle.ready.notify_waiters();
                tasks.spawn("secret-test-app", async move {
                    while let Some(req) = requests.recv().await {
                        let r = reply_for(app_id, &nodes, &req.op);
                        let _ = req.reply.send(r);
                    }
                });
            }
            ctx.shutdown.cancelled().await;
            tasks.shutdown(Duration::from_millis(200)).await;
            Ok(())
        })
    }
}

struct Rig {
    speech: Arc<SpeechRecording>,
    present: Arc<PresentationRecording>,
    mirrors: Arc<MirrorDirectory>,
    settings: Arc<arc_swap::ArcSwap<gorca_config::Settings>>,
    handle: TestHandle,
    shutdown: CancellationToken,
    core: tokio::task::JoinHandle<Result<(), gorca_core::CoreError>>,
    connector: tokio::task::JoinHandle<Result<(), ConnectorError>>,
}

async fn rig(apps: Vec<TestApp>) -> Rig {
    let speech = Arc::new(SpeechRecording::default());
    let present = Arc::new(PresentationRecording::default());
    let mut core = Core::new(CoreConfig::default())
        .with_speech(Arc::clone(&speech) as Arc<dyn SpeechOut>)
        .with_presentation_sink(Arc::clone(&present) as Arc<dyn PresentationSink>);
    let registry = core.connector_registrar(ConnectorId(1));
    let mirrors = core.mirrors();
    let settings = core.settings_cell();
    let shutdown = CancellationToken::new();
    let core_task = tokio::spawn(core.run(shutdown.clone()));
    let handle = TestHandle::default();
    let conn = TestConnector {
        apps: apps.clone(),
        handle: handle.clone(),
    };
    let ctx = ConnectorCtx {
        id: ConnectorId(1),
        registry,
        shutdown: shutdown.clone(),
        clock: Clock::System,
    };
    let conn_task = tokio::spawn(Box::new(conn).run(ctx));
    for a in &apps {
        handle.wait_app(&a.scope).await;
    }
    Rig {
        speech,
        present,
        mirrors,
        settings,
        handle,
        shutdown,
        core: core_task,
        connector: conn_task,
    }
}

impl Rig {
    async fn stop(self) {
        self.shutdown.cancel();
        assert_eq!(self.core.await.unwrap(), Ok(()));
        assert!(self.connector.await.unwrap().is_ok());
    }

    async fn wait_until(&self, what: &str, mut ok: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if ok() {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// Wait for a speech submission: `PresentationSink::record` runs inside `Reader::handle`
    /// before the runtime loop submits the utterance, so reading `speech.texts()` right after
    /// `wait_presented` can observe the record first (test race, not a product ordering).
    async fn wait_speech(&self, needle: &str) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let said = self.speech.texts();
            if said.iter().any(|t| t.contains(needle)) {
                return said;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for speech of {needle:?}: {said:?}"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    async fn wait_presented(&self, needle: &str, want_secret: bool) -> Vec<(String, bool)> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let seen = self.present.records();
            if seen
                .iter()
                .any(|(text, secret)| *secret == want_secret && text.contains(needle))
            {
                return seen;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for presentation of {needle:?} secret={want_secret}: {seen:?}"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

fn assert_presented_secret(seen: &[(String, bool)], needle: &str) {
    assert!(
        seen.iter()
            .any(|(text, secret)| *secret && text.contains(needle)),
        "the canary {needle:?} must be presented marked secret: {seen:?}"
    );
    assert!(
        seen.iter()
            .all(|(text, secret)| *secret || !text.contains(needle)),
        "a non-secret presentation leaked the canary {needle:?}: {seen:?}"
    );
}

fn assert_presented_visible(seen: &[(String, bool)], needle: &str) {
    assert!(
        seen.iter()
            .any(|(text, secret)| !*secret && text.contains(needle)),
        "ordinary text {needle:?} must be presented non-secret: {seen:?}"
    );
    assert!(
        seen.iter()
            .all(|(text, secret)| !*secret || !text.contains(needle)),
        "ordinary text {needle:?} must not be marked secret: {seen:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x6_cold_direct_focus_fetch_inside_modal_prompt_is_secret() {
    const CANARY: &str = "x6-fetch-canary-91ab2f, label";
    let app = TestApp {
        scope: "x6-fetch-app".to_owned(),
        announce: app_info("x6-fetch-app", "scripted", None, false),
        appeared: Some(app_info("x6-fetch-app", "scripted", None, false)),
        push: vec![
            node(1, None, Role::Dialog, StateSet::MODAL, "Unlock"),
            node(
                2,
                Some(1),
                Role::Heading,
                StateSet::empty(),
                "Enter password",
            ),
            node(
                3,
                Some(1),
                Role::PasswordEntry,
                StateSet::EDITABLE | StateSet::FOCUSABLE,
                "Password",
            ),
        ],
        // The canary node is NOT in the push/mirror before focus: only the Focus fetch returns it.
        fetch_only: vec![node(
            4,
            Some(1),
            Role::StaticText,
            StateSet::empty(),
            CANARY,
        )],
    };
    let rig = rig(vec![app]).await;
    // Wait for fusion to mark the modal dialog root and password node secret.
    rig.wait_until("modal subtree secret", || {
        rig.mirrors
            .lookup(rig.handle.key("x6-fetch-app", 1))
            .hit()
            .is_some_and(|s| s.is_sensitive())
    })
    .await;
    assert!(
        rig.mirrors
            .lookup(rig.handle.key("x6-fetch-app", 4))
            .hit()
            .is_none(),
        "the canary must be absent from the cache before the focus fetch"
    );
    rig.handle.focus("x6-fetch-app", 4);
    let seen = rig.wait_presented("x6-fetch-canary-91ab2f", true).await;
    assert_presented_secret(&seen, CANARY);
    let said = rig.wait_speech("x6-fetch-canary-91ab2f").await;
    assert!(
        said.iter().any(|t| t.contains("x6-fetch-canary-91ab2f")),
        "speech still presents the exposed text (PR-0): {said:?}"
    );
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x5_unresolved_placeholder_fetch_reply_is_fail_closed_before_appeared() {
    const CANARY: &str = "x5-preauth-canary-62df7a, label";
    let placeholder = app_info(":1.42", "unknown", None, false);
    let app = TestApp {
        scope: ":1.42".to_owned(),
        announce: placeholder,
        // Every connector starts with a placeholder; the real identity arrives later (or never).
        appeared: None,
        push: vec![],
        fetch_only: vec![
            node(1, None, Role::StaticText, StateSet::empty(), CANARY),
            node(
                2,
                None,
                Role::StaticText,
                StateSet::empty(),
                "ordinary-after-identity",
            ),
        ],
    };
    let rig = rig(vec![app]).await;
    rig.handle.focus(":1.42", 1);
    let seen = rig.wait_presented("x5-preauth-canary-62df7a", true).await;
    assert_presented_secret(&seen, CANARY);

    // Once the real (ordinary) identity is announced, later replies are no longer provisional.
    rig.handle
        .appeared(":1.42", app_info("ordinary-app", "gtk", None, false));
    tokio::time::sleep(Duration::from_millis(20)).await;
    rig.handle.focus(":1.42", 2);
    let seen = rig.wait_presented("ordinary-after-identity", false).await;
    assert_presented_visible(&seen, "ordinary-after-identity");
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x5_live_denylist_reload_marks_running_app_tree_and_fetches() {
    const EXISTING: &str = "x5-live-existing-3f8e1c";
    const FETCHED: &str = "x5-live-fetch-4a7d22, label";
    let loaded = gorca_config::load(
        Some("[security]\nsensitive_apps = [\"*live-target-app*\"]\n"),
        &gorca_config::Presets::default(),
    );
    assert!(loaded.file_ok, "settings must parse: {:?}", loaded.diags);
    let app = TestApp {
        scope: "live-target-app".to_owned(),
        announce: app_info("live-target-app", "scripted", None, false),
        appeared: Some(app_info("live-target-app", "scripted", None, false)),
        push: vec![
            node(1, None, Role::StaticText, StateSet::empty(), "live-visible"),
            node(2, None, Role::StaticText, StateSet::empty(), EXISTING),
        ],
        fetch_only: vec![node(3, None, Role::StaticText, StateSet::empty(), FETCHED)],
    };
    let rig = rig(vec![app]).await;
    rig.wait_until("initial tree visible", || {
        rig.mirrors
            .lookup(rig.handle.key("live-target-app", 1))
            .hit()
            .is_some()
            && rig
                .mirrors
                .lookup(rig.handle.key("live-target-app", 2))
                .hit()
                .is_some()
    })
    .await;
    for id in [1, 2] {
        assert!(
            !rig.mirrors
                .lookup(rig.handle.key("live-target-app", id))
                .hit()
                .expect("node")
                .is_sensitive(),
            "before the reload node {id} must be visible"
        );
    }
    rig.handle.focus("live-target-app", 1);
    let seen = rig.wait_presented("live-visible", false).await;
    assert_presented_visible(&seen, "live-visible");

    // Add the running application to the denylist at runtime.
    rig.settings.store(Arc::new(loaded.settings));

    // Focusing an already-cached node: the app pump must mark the existing mirror tree at once,
    // before the focus is presented.
    rig.handle.focus("live-target-app", 2);
    let seen = rig.wait_presented(EXISTING, true).await;
    assert_presented_secret(&seen, EXISTING);
    rig.wait_until("existing tree marked secret", || {
        [1, 2].iter().all(|id| {
            rig.mirrors
                .lookup(rig.handle.key("live-target-app", *id))
                .hit()
                .is_some_and(|s| {
                    s.is_sensitive()
                        && s.sem()
                            .entry
                            .as_ref()
                            .is_some_and(|e| e.sem.flags.contains(SemFlags::SECRET))
                })
        })
    })
    .await;
    for id in [1, 2] {
        let snap = rig
            .mirrors
            .lookup(rig.handle.key("live-target-app", id))
            .hit()
            .expect("node");
        assert!(
            snap.sem()
                .entry
                .as_ref()
                .is_some_and(|e| e.sem.flags.contains(SemFlags::SECRET)),
            "the existing mirror entry {id} must carry SECRET after the reload"
        );
    }

    // A cold direct fetch after the reload is marked by the dispatcher as well.
    rig.handle.focus("live-target-app", 3);
    let seen = rig.wait_presented("x5-live-fetch-4a7d22", true).await;
    assert_presented_secret(&seen, FETCHED);
    rig.wait_until("fetched node cached secret", || {
        rig.mirrors
            .lookup(rig.handle.key("live-target-app", 3))
            .hit()
            .is_some_and(|s| s.is_sensitive())
    })
    .await;
    let snap = rig
        .mirrors
        .lookup(rig.handle.key("live-target-app", 3))
        .hit()
        .expect("fetched node");
    assert!(
        snap.is_sensitive(),
        "the fetched snapshot after the live reload must be secret"
    );
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x6_verified_shell_lock_prompt_shape_is_secret_at_core_pipeline() {
    const CANARY: &str = "x6-shell-lock-canary-5d2c8e, label";
    let app = TestApp {
        scope: "gnome-shell".to_owned(),
        announce: app_info("gnome-shell", "scripted", Some("gnome-shell"), true),
        appeared: Some(app_info(
            "gnome-shell",
            "scripted",
            Some("gnome-shell"),
            true,
        )),
        push: vec![
            node(1, None, Role::Window, StateSet::empty(), "Main stage"),
            node(2, Some(1), Role::Window, StateSet::empty(), "Unlock"),
            node(
                3,
                Some(2),
                Role::PasswordEntry,
                StateSet::EDITABLE | StateSet::FOCUSABLE,
                "Password",
            ),
            node(
                4,
                Some(2),
                Role::StaticText,
                StateSet::empty(),
                "Click or press a key to unlock",
            ),
        ],
        // The label is a cold direct fetch inside the nested lock window.
        fetch_only: vec![node(
            5,
            Some(2),
            Role::StaticText,
            StateSet::empty(),
            CANARY,
        )],
    };
    let rig = rig(vec![app]).await;
    rig.wait_until("lock window secret", || {
        rig.mirrors
            .lookup(rig.handle.key("gnome-shell", 2))
            .hit()
            .is_some_and(|s| s.is_sensitive())
    })
    .await;
    assert!(
        rig.mirrors
            .lookup(rig.handle.key("gnome-shell", 5))
            .hit()
            .is_none(),
        "the canary must be absent from the cache before the focus fetch"
    );
    assert!(
        !rig.mirrors
            .lookup(rig.handle.key("gnome-shell", 1))
            .hit()
            .expect("main stage")
            .is_sensitive(),
        "the outermost Shell window stays visible"
    );
    rig.handle.focus("gnome-shell", 5);
    let seen = rig
        .wait_presented("x6-shell-lock-canary-5d2c8e", true)
        .await;
    assert_presented_secret(&seen, CANARY);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x6_fetch_with_missing_intermediate_parent_fails_closed() {
    const CANARY: &str = "x6-gap-canary-4b7d11, label";
    let app = TestApp {
        scope: "x6-gap-app".to_owned(),
        announce: app_info("x6-gap-app", "scripted", None, false),
        appeared: Some(app_info("x6-gap-app", "scripted", None, false)),
        push: vec![
            node(1, None, Role::Dialog, StateSet::MODAL, "Unlock"),
            node(
                3,
                Some(1),
                Role::PasswordEntry,
                StateSet::EDITABLE | StateSet::FOCUSABLE,
                "Password",
            ),
        ],
        // The reply's parent (2) is deliberately absent from the mirror: the ancestry chain
        // cannot be proven, so the fetch must fail closed while the app has a prompt subtree.
        fetch_only: vec![node(
            4,
            Some(2),
            Role::StaticText,
            StateSet::empty(),
            CANARY,
        )],
    };
    let rig = rig(vec![app]).await;
    rig.wait_until("modal subtree secret", || {
        rig.mirrors
            .lookup(rig.handle.key("x6-gap-app", 1))
            .hit()
            .is_some_and(|s| s.is_sensitive())
    })
    .await;
    assert!(
        rig.mirrors
            .lookup(rig.handle.key("x6-gap-app", 2))
            .hit()
            .is_none(),
        "the intermediate ancestor must be missing from the mirror"
    );
    rig.handle.focus("x6-gap-app", 4);
    let seen = rig.wait_presented("x6-gap-canary-4b7d11", true).await;
    assert_presented_secret(&seen, CANARY);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x6_fetch_with_an_ordinary_app_gap_stays_visible() {
    const TEXT: &str = "x6-gap-ordinary-7c2e90";
    let app = TestApp {
        scope: "x6-gap-ordinary".to_owned(),
        announce: app_info("x6-gap-ordinary", "scripted", None, false),
        appeared: Some(app_info("x6-gap-ordinary", "scripted", None, false)),
        push: vec![node(1, None, Role::StaticText, StateSet::empty(), "root")],
        fetch_only: vec![node(4, Some(2), Role::StaticText, StateSet::empty(), TEXT)],
    };
    let rig = rig(vec![app]).await;
    rig.wait_until("ordinary root cached", || {
        rig.mirrors
            .lookup(rig.handle.key("x6-gap-ordinary", 1))
            .hit()
            .is_some()
    })
    .await;
    rig.handle.focus("x6-gap-ordinary", 4);
    let seen = rig.wait_presented(TEXT, false).await;
    assert_presented_visible(&seen, TEXT);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x5_provisional_marks_are_released_after_ordinary_appeared() {
    const CANARY: &str = "x5-provisional-canary-2f9a41";
    let placeholder = app_info(":1.73", "unknown", None, false);
    let app = TestApp {
        scope: ":1.73".to_owned(),
        announce: placeholder,
        appeared: None,
        push: vec![
            node(1, None, Role::StaticText, StateSet::empty(), CANARY),
            node(
                2,
                None,
                Role::StaticText,
                StateSet::empty(),
                "other-ordinary",
            ),
        ],
        fetch_only: vec![],
    };
    let rig = rig(vec![app]).await;
    rig.wait_until("placeholder push secret", || {
        rig.mirrors
            .lookup(rig.handle.key(":1.73", 1))
            .hit()
            .is_some_and(|s| s.is_sensitive())
    })
    .await;
    rig.handle.focus(":1.73", 1);
    let seen = rig.wait_presented(CANARY, true).await;
    assert_presented_secret(&seen, CANARY);

    rig.handle
        .appeared(":1.73", app_info("ordinary-app", "gtk", None, false));
    rig.wait_until("provisional mark released", || {
        rig.mirrors
            .lookup(rig.handle.key(":1.73", 1))
            .hit()
            .is_some_and(|s| !s.is_sensitive())
    })
    .await;
    rig.handle.focus(":1.73", 2);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let seen = rig.present.records();
        if seen
            .iter()
            .any(|(text, secret)| !*secret && text.contains("other-ordinary"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for node 2: {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    rig.handle.focus(":1.73", 1);
    loop {
        let seen = rig.present.records();
        if seen
            .iter()
            .any(|(text, secret)| !*secret && text.contains(CANARY))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for visible presentation after ordinary Appeared: {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let seen = rig.present.records();
    // The pre-Appeared presentation may have been secret, but after the release no new
    // presentation of the canary may be marked secret.
    let secret_count = seen
        .iter()
        .filter(|(text, secret)| *secret && text.contains(CANARY))
        .count();
    let visible_count = seen
        .iter()
        .filter(|(text, secret)| !*secret && text.contains(CANARY))
        .count();
    assert_eq!(
        secret_count, 1,
        "only the pre-Appeared presentation is secret: {seen:?}"
    );
    assert!(visible_count >= 1, "{seen:?}");
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x5_provisional_marks_survive_empty_and_placeholder_appeared() {
    const CANARY: &str = "x5-empty-canary-5c1e7b";
    const COLD: &str = "x5-empty-cold-7a2d44";
    let placeholder = app_info(":1.76", "unknown", None, false);
    let app = TestApp {
        scope: ":1.76".to_owned(),
        announce: placeholder,
        appeared: None,
        push: vec![node(1, None, Role::StaticText, StateSet::empty(), CANARY)],
        fetch_only: vec![node(2, None, Role::StaticText, StateSet::empty(), COLD)],
    };
    let rig = rig(vec![app]).await;
    rig.wait_until("placeholder push secret", || {
        rig.mirrors
            .lookup(rig.handle.key(":1.76", 1))
            .hit()
            .is_some_and(|s| s.is_sensitive())
    })
    .await;
    rig.handle.focus(":1.76", 1);
    let seen = rig.wait_presented(CANARY, true).await;
    assert_presented_secret(&seen, CANARY);

    // An empty Appeared from a connector that could not identify the app is still a
    // placeholder (R5-1): it must not resolve the identity or release the provisional mark.
    rig.handle.appeared(":1.76", app_info("", "", None, false));
    rig.wait_until("empty Appeared handled", || {
        rig.mirrors
            .app_name(rig.handle.key(":1.76", 1).app)
            .as_deref()
            == Some("")
    })
    .await;
    assert!(
        rig.mirrors
            .lookup(rig.handle.key(":1.76", 1))
            .hit()
            .expect("canary")
            .is_sensitive(),
        "an empty Appeared must not release provisional X-5 marks"
    );
    rig.handle.focus(":1.76", 2);
    let seen = rig.wait_presented(COLD, true).await;
    assert_presented_secret(&seen, COLD);
    rig.wait_until("cold fetch marked provisional", || {
        rig.mirrors
            .lookup(rig.handle.key(":1.76", 2))
            .hit()
            .is_some_and(|s| s.is_sensitive())
    })
    .await;

    // A placeholder toolkit/name is likewise unresolved and keeps the marks.
    rig.handle
        .appeared(":1.76", app_info(":1.76", "unknown", None, false));
    rig.wait_until("placeholder Appeared handled", || {
        rig.mirrors
            .app_name(rig.handle.key(":1.76", 1).app)
            .as_deref()
            == Some(":1.76")
    })
    .await;
    for id in [1u64, 2] {
        assert!(
            rig.mirrors
                .lookup(rig.handle.key(":1.76", id))
                .hit()
                .expect("node")
                .is_sensitive(),
            "a placeholder Appeared must not release node {id}"
        );
    }

    // Only a resolved ordinary identity releases the provisional marks.
    rig.handle
        .appeared(":1.76", app_info("ordinary-app", "gtk", None, false));
    rig.wait_until("ordinary Appeared released provisional marks", || {
        [1u64, 2].iter().all(|id| {
            rig.mirrors
                .lookup(rig.handle.key(":1.76", *id))
                .hit()
                .is_some_and(|s| !s.is_sensitive())
        })
    })
    .await;
    rig.handle.focus(":1.76", 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let seen = rig.present.records();
        if seen
            .iter()
            .any(|(text, secret)| !*secret && text.contains(CANARY))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for visible presentation after ordinary Appeared: {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x6_fetch_with_an_ordinary_password_in_app_gap_stays_visible() {
    const TEXT: &str = "x6-gap-ordinary-password-3e9a17";
    let app = TestApp {
        scope: "x6-gap-password".to_owned(),
        announce: app_info("x6-gap-password", "scripted", None, false),
        appeared: Some(app_info("x6-gap-password", "scripted", None, false)),
        push: vec![
            node(1, None, Role::Window, StateSet::empty(), "Main"),
            node(
                2,
                Some(1),
                Role::PasswordEntry,
                StateSet::EDITABLE | StateSet::FOCUSABLE,
                "Password",
            ),
            node(
                3,
                Some(1),
                Role::StaticText,
                StateSet::empty(),
                "ordinary-field",
            ),
        ],
        // The reply's parent (9) is missing from the mirror; the app also has an ordinary
        // password field elsewhere (R5-5).
        fetch_only: vec![node(4, Some(9), Role::StaticText, StateSet::empty(), TEXT)],
    };
    let rig = rig(vec![app]).await;
    rig.wait_until("ordinary password tree cached", || {
        [1u64, 2, 3].iter().all(|id| {
            rig.mirrors
                .lookup(rig.handle.key("x6-gap-password", *id))
                .hit()
                .is_some()
        })
    })
    .await;
    rig.handle.focus("x6-gap-password", 4);
    let seen = rig.wait_presented(TEXT, false).await;
    assert_presented_visible(&seen, TEXT);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x5_provisional_marks_stay_sticky_for_a_sensitive_appeared() {
    const CANARY: &str = "x5-provisional-sticky-8b3c10";
    let placeholder = app_info(":1.74", "unknown", None, false);
    let app = TestApp {
        scope: ":1.74".to_owned(),
        announce: placeholder,
        appeared: None,
        push: vec![node(1, None, Role::StaticText, StateSet::empty(), CANARY)],
        fetch_only: vec![],
    };
    let rig = rig(vec![app]).await;
    rig.wait_until("placeholder push secret", || {
        rig.mirrors
            .lookup(rig.handle.key(":1.74", 1))
            .hit()
            .is_some_and(|s| s.is_sensitive())
    })
    .await;
    // R5-1: an empty/placeholder Appeared cannot release the provisional mark either.
    rig.handle.appeared(":1.74", app_info("", "", None, false));
    rig.wait_until("empty Appeared handled", || {
        rig.mirrors
            .app_name(rig.handle.key(":1.74", 1).app)
            .as_deref()
            == Some("")
    })
    .await;
    assert!(
        rig.mirrors
            .lookup(rig.handle.key(":1.74", 1))
            .hit()
            .expect("canary")
            .is_sensitive(),
        "an empty Appeared must not release the provisional mark before a sensitive identity"
    );
    rig.handle.appeared(
        ":1.74",
        app_info("KeePassXC", "gtk", Some("keepassxc"), false),
    );
    rig.wait_until("sensitive app sticky tree", || {
        rig.mirrors
            .lookup(rig.handle.key(":1.74", 1))
            .hit()
            .is_some_and(|s| {
                s.is_sensitive()
                    && s.sem()
                        .entry
                        .as_ref()
                        .is_some_and(|e| e.sem.flags.contains(SemFlags::SECRET))
            })
    })
    .await;
    rig.handle.focus(":1.74", 1);
    let seen = rig.wait_presented(CANARY, true).await;
    assert_presented_secret(&seen, CANARY);
    tokio::time::sleep(Duration::from_millis(20)).await;
    let seen = rig.present.records();
    assert!(
        seen.iter()
            .all(|(text, secret)| *secret || !text.contains(CANARY)),
        "a sensitive app must never present the canary visible: {seen:?}"
    );
    rig.stop().await;
}
