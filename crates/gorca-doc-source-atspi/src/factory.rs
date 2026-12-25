// SPDX-License-Identifier: GPL-3.0-or-later
//! The AT-SPI [`DocSourceFactory`]: everything the core must not know about a browser's AT-SPI
//! surface (browse-mode design section 6, ADR-0003 AM-10).
//!
//! * `is_web` / `needs_warm`: by the toolkit and application name the connector reported (Gecko
//!   serves AT-SPI from a lazily populated parent-process cache, so it needs a warm-up);
//! * `warm`: activate the cache domains once per application ([`crate::warm`]);
//! * `locate`: walk `Accessible.Parent` from a focused node to the top-level `DOCUMENT_WEB`;
//! * `create`: an [`AtspiDocSource`] over the application's peer-to-peer connections.
//!
//! The factory never reads the environment (the runtime directory comes from the caller) and
//! never blocks: every call carries a deadline.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gorca_doc_source_api::{
    ActivationBridge, DocSource, DocSourceFactory, SourceError, WarmOutcome, WarmReport,
};
use gorca_model::{AppId, AppInfo, NodeKey, TextUnit, WebEngine};
use gorca_rt::{BoxFuture, Deadline, mpsc};

use crate::p2p::{AppConn, ConnectOpts};
use crate::roles::raw;
use crate::source::{AtspiDocSource, SourceConfig};
use crate::warm::warm_domains;
use crate::wire::{self, AttrInterner};

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
/// Hops of the parent walk (a deeply nested page plus a few frames).
const MAX_HOPS: usize = 96;
/// Calls and depth of the search for any document of an application.
const FIND_CALLS: usize = 64;
const FIND_DEPTH: usize = 6;
const STEP: Duration = Duration::from_millis(400);

/// How the factory turns the core's keys into bus names and object paths. Implemented by the
/// daemon over the connector's tables; the core never sees paths.
pub trait PathResolver: Send + Sync + 'static {
    /// The unique bus name of the application.
    fn bus_of(&self, app: AppId) -> Option<Arc<str>>;
    /// The object path of a node the connector has seen.
    fn path_of(&self, key: NodeKey) -> Option<Arc<str>>;
    /// Remember paths the document source fetched so the connector's `Locate` can resolve the
    /// same `NodeKey` (M-1: the doc source and connector share the FNV path identity, but the
    /// connector's reverse table is not populated by document fetches). A sink that is not the
    /// connector (tests, tools) ignores them.
    fn remember_paths(&self, _app: AppId, _nodes: &[(NodeKey, String)]) {}
    /// The a11y bus address, once the connector resolved it.
    fn a11y_address(&self) -> Option<String>;
}

struct AppEntry {
    conn: Arc<AppConn>,
    interner: Arc<AttrInterner>,
}

/// Creates AT-SPI document sources. Cloning shares the connections.
#[derive(Clone)]
pub struct AtspiDocSourceFactory {
    inner: Arc<Inner>,
}

struct Inner {
    resolver: Arc<dyn PathResolver>,
    runtime_dir: PathBuf,
    bus: tokio::sync::OnceCell<zbus::Connection>,
    apps: tokio::sync::Mutex<HashMap<AppId, Arc<AppEntry>>>,
    /// Paths of document roots the factory located (the connector may not know them).
    roots: Mutex<HashMap<NodeKey, String>>,
    /// Sources read and report the document URL (see `SourceConfig::report_url`).
    report_url: std::sync::atomic::AtomicBool,
    /// Optional Web Bridge port shared by every document source (ADR-0040 W-2).
    bridge: std::sync::OnceLock<Arc<dyn ActivationBridge>>,
}

impl std::fmt::Debug for AtspiDocSourceFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AtspiDocSourceFactory")
            .finish_non_exhaustive()
    }
}

fn dl(d: Duration) -> Deadline {
    Deadline(Instant::now() + d)
}

fn is_gecko(info: &AppInfo) -> bool {
    info.web_engine == WebEngine::Gecko
}

fn is_blink(info: &AppInfo) -> bool {
    info.web_engine == WebEngine::Blink
}

/// `Properties.Get(Accessible, "Parent")`: `(bus, path)` of the parent reference.
async fn parent_of(conn: &AppConn, path: &str) -> Option<(String, String)> {
    let m = conn
        .call(
            conn.next_lane(),
            dl(STEP),
            path,
            PROPERTIES,
            "Get",
            &(ACCESSIBLE, "Parent"),
        )
        .await
        .ok()?;
    wire::parse_variant_ref(m.body().data().bytes()).ok()
}

async fn role_of(conn: &AppConn, path: &str) -> Option<u32> {
    let m = conn
        .call(conn.next_lane(), dl(STEP), path, ACCESSIBLE, "GetRole", &())
        .await
        .ok()?;
    wire::parse_u32(m.body().data().bytes()).ok()
}

/// Walk up from `path`; the topmost `DOCUMENT_WEB` on the way is the top-level document.
pub async fn top_document(conn: &AppConn, path: &str) -> Option<String> {
    let mut cur = path.to_owned();
    let mut top: Option<String> = None;
    for _ in 0..MAX_HOPS {
        let role = role_of(conn, &cur).await?;
        if role == raw::DOCUMENT_WEB {
            top = Some(cur.clone());
        }
        if role == raw::APPLICATION {
            break;
        }
        let Some((_, parent)) = parent_of(conn, &cur).await else {
            break;
        };
        if parent.is_empty() || parent.ends_with("/null") || parent == cur {
            break;
        }
        cur = parent;
    }
    top
}

/// AT-SPI relation type `ATSPI_RELATION_EMBEDS`: on Gecko's root (the frame), its target is the
/// primary (selected) content document (`RootAccessible.cpp`; Orca's `active_document`).
const RELATION_EMBEDS: u32 = 13;

/// The toolkit's own window of the browser (GTK: a frame holding one childless panel) gets the
/// focus when the window is activated, while the keyboard focus stays in the page: no document
/// is an ancestor. For exactly that shape, the page is the selected tab's document of the
/// browser's own frame with the same title. Anything else outside a document (the address bar,
/// a toolbar button, a menu) is the browser's interface and has no document.
///
/// The answer must be unambiguous: with two frames of the same title (two windows of one page)
/// or no single showing document there is no answer, and the focus follows the existing path.
pub async fn window_document(conn: &AppConn, path: &str) -> Option<String> {
    window_document_from(conn, ROOT, path).await
}

/// [`window_document`] with the application root named (the tests' fake peer has its own).
pub async fn window_document_from(conn: &AppConn, root: &str, path: &str) -> Option<String> {
    if role_of(conn, path).await? != raw::PANEL {
        return None;
    }
    let m = conn
        .call(
            conn.next_lane(),
            dl(STEP),
            path,
            ACCESSIBLE,
            "GetChildren",
            &(),
        )
        .await
        .ok()?;
    if !wire::parse_children(m.body().data().bytes())
        .ok()?
        .is_empty()
    {
        return None;
    }
    let (_, window) = parent_of(conn, path).await?;
    if window.is_empty() || window.ends_with("/null") {
        return None;
    }
    if !matches!(role_of(conn, &window).await?, raw::FRAME | raw::WINDOW) {
        return None;
    }
    let title = name_of(conn, &window).await?;
    if title.is_empty() {
        return None;
    }
    let m = conn
        .call(
            conn.next_lane(),
            dl(STEP),
            root,
            ACCESSIBLE,
            "GetChildren",
            &(),
        )
        .await
        .ok()?;
    let mut twins = Vec::new();
    for (_, frame) in wire::parse_children(m.body().data().bytes()).ok()? {
        if frame != window
            && matches!(role_of(conn, &frame).await, Some(raw::FRAME | raw::WINDOW))
            && name_of(conn, &frame).await.as_deref() == Some(title.as_str())
        {
            twins.push(frame);
        }
    }
    // Two windows with one title: nothing says which one the toolkit's window belongs to.
    let [frame] = twins.as_slice() else {
        return None;
    };
    if let Some(doc) = embedded_document(conn, frame).await {
        return Some(doc);
    }
    single_showing_document(conn, frame).await
}

/// The document the frame's `EMBEDS` relation names, when it is a showing web document. Gecko
/// builds its relations cache on the first request: an empty answer is asked again once.
async fn embedded_document(conn: &AppConn, frame: &str) -> Option<String> {
    for attempt in 0..2 {
        let m = conn
            .call(
                conn.next_lane(),
                dl(STEP),
                frame,
                ACCESSIBLE,
                "GetRelationSet",
                &(),
            )
            .await
            .ok()?;
        let rels = wire::parse_relations(m.body().data().bytes()).ok()?;
        if let Some(target) = rels
            .into_iter()
            .find(|(t, _)| *t == RELATION_EMBEDS)
            .and_then(|(_, ts)| ts.into_iter().next())
            .map(|(_, p)| p)
        {
            let is_doc = role_of(conn, &target).await == Some(raw::DOCUMENT_WEB);
            return (is_doc && is_showing(conn, &target).await).then_some(target);
        }
        if attempt == 0 {
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    }
    None
}

async fn is_showing(conn: &AppConn, path: &str) -> bool {
    let Ok(m) = conn
        .call(
            conn.next_lane(),
            dl(STEP),
            path,
            ACCESSIBLE,
            "GetState",
            &(),
        )
        .await
    else {
        return false;
    };
    wire::parse_state(m.body().data().bytes())
        .is_ok_and(|st| st & (1 << crate::roles::state_bit::SHOWING) != 0)
}

async fn name_of(conn: &AppConn, path: &str) -> Option<String> {
    let m = conn
        .call(
            conn.next_lane(),
            dl(STEP),
            path,
            PROPERTIES,
            "Get",
            &(ACCESSIBLE, "Name"),
        )
        .await
        .ok()?;
    wire::parse_variant_string(m.body().data().bytes())
        .ok()
        .map(str::to_owned)
}

/// Breadth-first search below `top` (a few levels, a bounded number of calls) for web
/// documents (not entered). The one showing document, or `None` when there are none or several
/// (background tabs stay in Gecko's tree: without `EMBEDS` the choice would be a guess).
async fn single_showing_document(conn: &AppConn, top: &str) -> Option<String> {
    const DEPTH: usize = 7;
    const CALLS: usize = 320;
    let mut queue: std::collections::VecDeque<(String, usize)> = std::collections::VecDeque::new();
    queue.push_back((top.to_owned(), 0));
    let mut calls = 0usize;
    let mut showing: Option<String> = None;
    while let Some((p, depth)) = queue.pop_front() {
        if calls >= CALLS {
            return None;
        }
        calls += 1;
        if depth > 0 && role_of(conn, &p).await == Some(raw::DOCUMENT_WEB) {
            if is_showing(conn, &p).await {
                if showing.is_some() {
                    return None;
                }
                showing = Some(p);
            }
            continue;
        }
        if depth >= DEPTH {
            continue;
        }
        calls += 1;
        let Ok(m) = conn
            .call(
                conn.next_lane(),
                dl(STEP),
                &p,
                ACCESSIBLE,
                "GetChildren",
                &(),
            )
            .await
        else {
            continue;
        };
        if let Ok(kids) = wire::parse_children(m.body().data().bytes()) {
            for (_, kid) in kids {
                queue.push_back((kid, depth + 1));
            }
        }
    }
    showing
}

/// Breadth-first search from the application root for any web document.
pub async fn any_document(conn: &AppConn) -> Option<String> {
    let mut queue: std::collections::VecDeque<(String, usize)> = std::collections::VecDeque::new();
    queue.push_back((ROOT.to_owned(), 0));
    let mut calls = 0usize;
    while let Some((p, depth)) = queue.pop_front() {
        if calls >= FIND_CALLS {
            return None;
        }
        calls += 1;
        if role_of(conn, &p).await == Some(raw::DOCUMENT_WEB) {
            return Some(p);
        }
        if depth >= FIND_DEPTH {
            continue;
        }
        calls += 1;
        let Ok(m) = conn
            .call(
                conn.next_lane(),
                dl(STEP),
                &p,
                ACCESSIBLE,
                "GetChildren",
                &(),
            )
            .await
        else {
            continue;
        };
        if let Ok(kids) = wire::parse_children(m.body().data().bytes()) {
            for (_, kid) in kids {
                queue.push_back((kid, depth + 1));
            }
        }
    }
    None
}

impl AtspiDocSourceFactory {
    /// `runtime_dir` is the directory application sockets must live under (the caller resolves
    /// it; library crates never read the environment).
    pub fn new(resolver: Arc<dyn PathResolver>, runtime_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(Inner {
                resolver,
                runtime_dir,
                bus: tokio::sync::OnceCell::new(),
                apps: tokio::sync::Mutex::new(HashMap::new()),
                roots: Mutex::new(HashMap::new()),
                report_url: std::sync::atomic::AtomicBool::new(false),
                bridge: std::sync::OnceLock::new(),
            }),
        }
    }

    /// Share one Web Bridge port with every source this factory creates (ADR-0040 W-2).
    #[must_use]
    pub fn with_activation_bridge(self, bridge: Arc<dyn ActivationBridge>) -> Self {
        let _ = self.inner.bridge.set(bridge);
        self
    }

    /// Forget an application (it went away): its connections close.
    pub async fn forget(&self, app: AppId) {
        self.inner.apps.lock().await.remove(&app);
        self.inner
            .roots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|k, _| k.app != app);
    }
}

impl Inner {
    async fn bus(&self) -> Result<&zbus::Connection, SourceError> {
        self.bus
            .get_or_try_init(|| async {
                let addr = self
                    .resolver
                    .a11y_address()
                    .ok_or_else(|| SourceError::Protocol("a11y bus address unknown".into()))?;
                let builder = zbus::connection::Builder::address(addr.as_str())
                    .map_err(|e| SourceError::Protocol(e.to_string()))?;
                gorca_dbus::with_deadline(dl(Duration::from_secs(2)), builder.build())
                    .await
                    .map_err(|e| SourceError::Protocol(e.to_string()))
            })
            .await
    }

    async fn entry(&self, app: AppId) -> Result<Arc<AppEntry>, SourceError> {
        if let Some(e) = self.apps.lock().await.get(&app) {
            return Ok(Arc::clone(e));
        }
        let name = self.resolver.bus_of(app).ok_or(SourceError::Detached)?;
        let bus = self.bus().await?;
        let conn = AppConn::connect(bus, &name, &ConnectOpts::new(self.runtime_dir.clone()))
            .await
            .map_err(|e| SourceError::Protocol(e.to_string()))?;
        let entry = Arc::new(AppEntry {
            conn: Arc::new(conn),
            interner: Arc::new(AttrInterner::default()),
        });
        self.apps.lock().await.insert(app, Arc::clone(&entry));
        Ok(entry)
    }

    fn remember_root(&self, key: NodeKey, path: &str) {
        self.roots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, path.to_owned());
        self.resolver
            .remember_paths(key.app, &[(key, path.to_owned())]);
    }

    fn root_path(&self, key: NodeKey) -> Option<String> {
        if let Some(p) = self
            .roots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return Some(p.clone());
        }
        self.resolver.path_of(key).map(|p| p.to_string())
    }
}

impl DocSourceFactory for AtspiDocSourceFactory {
    fn is_web(&self, info: &AppInfo) -> bool {
        is_gecko(info) || is_blink(info)
    }

    fn needs_warm(&self, info: &AppInfo) -> bool {
        is_gecko(info)
    }

    fn warm(
        &self,
        app: AppId,
        _info: &AppInfo,
        hint: Option<NodeKey>,
    ) -> BoxFuture<'static, Result<WarmOutcome, SourceError>> {
        let me = Arc::clone(&self.inner);
        Box::pin(async move {
            let entry = me.entry(app).await?;
            let doc = match hint.and_then(|h| me.resolver.path_of(h)) {
                Some(p) => top_document(&entry.conn, &p).await,
                None => any_document(&entry.conn).await,
            };
            let Some(doc) = doc else {
                return Ok(WarmOutcome::NoDocument);
            };
            let r = warm_domains(
                &entry.conn,
                &entry.interner,
                &doc,
                Duration::from_millis(2000),
            )
            .await;
            Ok(WarmOutcome::Done(WarmReport {
                ready: r.ready,
                waited: r.waited,
                probes: r.probes,
                blocked: r.blocked,
                slept: r.slept,
                rounds: r.rounds,
                sampled_nodes: r.sampled_nodes,
                tagged_nodes: r.tagged_nodes,
            }))
        })
    }

    fn locate(
        &self,
        app: AppId,
        _info: &AppInfo,
        focus: NodeKey,
    ) -> BoxFuture<'static, Result<Option<NodeKey>, SourceError>> {
        let me = Arc::clone(&self.inner);
        Box::pin(async move {
            let Some(path) = me.resolver.path_of(focus) else {
                return Ok(None);
            };
            let entry = me.entry(app).await?;
            let top = match top_document(&entry.conn, &path).await {
                Some(t) => Some(t),
                None => window_document(&entry.conn, &path).await,
            };
            let Some(top) = top else {
                return Ok(None);
            };
            let key = NodeKey {
                app,
                local: gorca_dbus::drain::local_id(&top),
            };
            me.remember_root(key, &top);
            Ok(Some(key))
        })
    }

    fn set_report_url(&self, on: bool) {
        self.inner
            .report_url
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    fn create(
        &self,
        app: AppId,
        info: &AppInfo,
        root: NodeKey,
    ) -> BoxFuture<'static, Result<Box<dyn DocSource>, SourceError>> {
        let me = Arc::clone(&self.inner);
        let gecko = is_gecko(info);
        let blink = is_blink(info);
        // The engine's S-1 quirk rows and trust table are data in `gorca-sem-atspi`, selected by
        // the same facts the connector reported (never by a name test here).
        let fuse = crate::norm::fuse_setup(info);
        let report_url = me.report_url.load(std::sync::atomic::Ordering::Relaxed);
        Box::pin(async move {
            let entry = me.entry(app).await?;
            let path = me.root_path(root).ok_or(SourceError::NotSupported)?;
            let unit = if gecko {
                TextUnit::Utf16Bom
            } else {
                TextUnit::Scalar
            };
            let (_closed, events) = mpsc::channel(1);
            let mut config = SourceConfig::browse(unit, blink);
            config.fetch.quirks = if gecko {
                crate::extras::WebQuirks::GECKO
            } else if blink {
                crate::extras::WebQuirks::BLINK
            } else {
                crate::extras::WebQuirks::NONE
            };
            config.report_url = report_url;
            // X-10: the source probes the window frame for private/incognito markers only for
            // the engines whose AT-SPI surface is known.
            config.privacy = if gecko {
                gorca_model::WebEngine::Gecko
            } else if blink {
                gorca_model::WebEngine::Blink
            } else {
                gorca_model::WebEngine::None
            };
            let (source, _metrics) =
                AtspiDocSource::new(Arc::clone(&entry.conn), path, config, events);
            let mut source = source
                .with_interner(Arc::clone(&entry.interner))
                .with_fuse_setup(fuse)
                .with_path_bridge(app, Arc::clone(&me.resolver));
            if let Some(bridge) = me.bridge.get() {
                source = source.with_activation_bridge(Arc::clone(bridge));
            }
            Ok(Box::new(source) as Box<dyn DocSource>)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gorca_model::ConnectorKind;

    use super::*;

    /// What the connector hands over: the engine from its toolkit table.
    fn info(toolkit: &str, name: &str) -> AppInfo {
        AppInfo {
            toolkit: Arc::from(toolkit),
            app_name: Arc::from(name),
            pid: None,
            connector_kind: ConnectorKind::Atspi,
            verified_shell: false,
            dump_complete: false,
            exe: None,
            evidence: Box::default(),
            same_uid: true,
            text_unit: gorca_model::TextUnit::Scalar,
            text_insert_slack: 0,
            edit_quirks: gorca_model::EditQuirks::default(),
            page_events_settle_ms: 0,
            web_engine: gorca_model::WebEngine::None,
            root: None,
            sem_tables: None,
        }
    }

    fn with_engine(mut i: AppInfo, e: WebEngine) -> AppInfo {
        i.web_engine = e;
        i
    }

    #[test]
    fn the_web_engine_comes_from_the_connectors_row_not_from_the_name() {
        let g = with_engine(info("Gecko", "Firefox"), WebEngine::Gecko);
        let c = with_engine(info("Chromium", "Google Chrome"), WebEngine::Blink);
        let n = info("GTK 4.14", "Settings");
        assert!(is_gecko(&g) && !is_blink(&g));
        assert!(is_blink(&c) && !is_gecko(&c));
        assert!(!is_gecko(&n) && !is_blink(&n));
        // A name alone says nothing: the connector's classification is the one source.
        assert!(!is_blink(&info("gtk", "chromium")));
    }
    #[derive(Default)]
    struct RecordingResolver {
        known: Mutex<HashMap<NodeKey, Arc<str>>>,
        remembered: Mutex<Vec<(AppId, NodeKey, String)>>,
    }

    impl PathResolver for RecordingResolver {
        fn bus_of(&self, _app: AppId) -> Option<Arc<str>> {
            None
        }

        fn path_of(&self, key: NodeKey) -> Option<Arc<str>> {
            self.known
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&key)
                .cloned()
        }

        fn remember_paths(&self, app: AppId, nodes: &[(NodeKey, String)]) {
            self.remembered
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(nodes.iter().map(|(k, p)| (app, *k, p.clone())));
        }

        fn a11y_address(&self) -> Option<String> {
            None
        }
    }

    #[test]
    fn remember_root_hands_the_document_root_to_the_connector_bridge() {
        let rec = Arc::new(RecordingResolver::default());
        let inner = Inner {
            resolver: rec.clone() as Arc<dyn PathResolver>,
            runtime_dir: PathBuf::new(),
            bus: tokio::sync::OnceCell::new(),
            apps: tokio::sync::Mutex::new(HashMap::new()),
            roots: Mutex::new(HashMap::new()),
            report_url: std::sync::atomic::AtomicBool::new(false),
            bridge: std::sync::OnceLock::new(),
        };
        let app = AppId {
            connector: gorca_model::ConnectorId(1),
            serial: 7,
        };
        let path = "/org/a11y/atspi/accessible/42";
        let key = NodeKey {
            app,
            local: gorca_dbus::drain::local_id(path),
        };
        inner.remember_root(key, path);
        assert_eq!(inner.root_path(key).as_deref(), Some(path));
        let seen = rec
            .remembered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, app, "the doc source's app reaches the bridge");
        assert_eq!(seen[0].1, key);
        assert_eq!(seen[0].2, path);

        // A root the factory did not remember itself resolves through the connector's path
        // table too (Locate/create started from a connector-observed node).
        let other = NodeKey {
            app,
            local: gorca_dbus::drain::local_id("/org/a11y/atspi/accessible/77"),
        };
        rec.known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(other, Arc::from("/org/a11y/atspi/accessible/77"));
        assert_eq!(
            inner.root_path(other).as_deref(),
            Some("/org/a11y/atspi/accessible/77")
        );
    }
}
