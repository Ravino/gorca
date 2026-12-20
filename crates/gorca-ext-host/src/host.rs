// SPDX-License-Identifier: GPL-3.0-or-later
//! The host: loads manifests and components, matches them to applications, owns the worker that
//! runs commands and flushes settings, and implements the core's [`ExtSource`] hook points.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

use gorca_core::chooser::ext::ExtPageReply;
use gorca_core::{
    AppExt, ContextMask, ExtCmdSpec, ExtCommands, ExtNode, ExtSink, ExtSource, ExtVerdict,
    MirrorDirectory, NoticeFacts, PolicyMoment, PolicyVerdict, PolicyView, PresentContext,
};
use gorca_ext_api as api;
use gorca_model::{AppId, AppInfo, NodeEvent, Segment};
use gorca_rt::ProbeLane;

use crate::chooser::{
    HostChooserPort, MAX_CHOOSER_CATEGORIES, MAX_CHOOSER_NAME_CHARS, MAX_CHOOSER_SOURCES_PER_EXT,
    api_effects_to_core, api_page_to_core, ext_title,
};
use crate::convert::{
    MAX_NODE_TEXT_CHARS, MAX_SEGMENT_CHARS, event_to_ext, node_to_ext, segments_from_ext,
};
use crate::instance::{ExtStats, ExtStatsSnapshot, HookKind, InstShared};
use crate::kv::SettingsKv;
use crate::manifest::{ExtBackend, HookSet, Manifest, order_matching};
use crate::manifest_file::MAX_MANIFEST_BYTES;
use crate::native::NativeFactory;
use crate::slot::{Decision, Factory, Job, LoadedExt, Outcome, Slot};
use crate::wasm::{ExtEngine, WasmModule};

/// Largest component the loader reads.
const MAX_MODULE_BYTES: u64 = 32 * 1024 * 1024;
/// Most extensions one host loads.
pub const MAX_EXTENSIONS: usize = 64;
/// Commands queued for the worker before the next one is dropped.
const COMMAND_QUEUE: usize = 256;
/// Worker threads: a command that runs to its limit, or a rebuild, never queues everyone else
/// behind a single thread.
const WORKERS: usize = 2;
/// How long a worker waits for a job before answering a liveness probe and checking settings
/// (well under the 250 ms probe timeout).
const WORKER_POLL: Duration = Duration::from_millis(100);

/// What loading one extension came to. A failure here never reaches the core.
#[derive(Debug)]
pub struct LoadReport {
    pub path: PathBuf,
    pub name: Option<String>,
    pub result: Result<(), String>,
}

/// Builds an [`ExtHost`].
#[derive(Debug)]
pub struct ExtHostBuilder {
    nodes: Arc<MirrorDirectory>,
    kv: Arc<SettingsKv>,
    engine: Option<Arc<ExtEngine>>,
    exts: Vec<Arc<LoadedExt>>,
    reports: Vec<LoadReport>,
    bind_errors: Vec<String>,
    skip: Vec<String>,
    /// Catalog namespaces this host registered (unregistered when the host stops).
    catalogs: Vec<String>,
    /// Liveness probe answered by the host's worker loop (ADR-0013 section 2.3).
    probe: Option<ProbeLane>,
    /// `GORCA_TEST_PLUGIN_TRAP=1`: arm three injected faults per (extension, app) slot (M11 H3).
    test_trap: bool,
}

impl ExtHostBuilder {
    /// Do not load the extension called `name` from a directory (the daemon's `--shell-policy=
    /// native` keeps the Shell component out). A skipped extension is not an error.
    #[must_use]
    pub fn skip(mut self, name: &str) -> Self {
        self.skip.push(name.to_owned());
        self
    }

    fn engine(&mut self) -> Result<Arc<ExtEngine>, String> {
        if let Some(e) = &self.engine {
            return Ok(Arc::clone(e));
        }
        let e = ExtEngine::new().map_err(|e| format!("cannot start wasmtime: {e:#}"))?;
        self.engine = Some(Arc::clone(&e));
        Ok(e)
    }

    /// Persist the settings KV in `path` (default: memory only).
    #[must_use]
    pub fn settings_file(mut self, path: PathBuf) -> Self {
        self.kv = Arc::new(SettingsKv::with_file(path));
        self
    }

    /// Answer liveness probes from the host's worker loop.
    #[must_use]
    pub fn probe(mut self, lane: ProbeLane) -> Self {
        self.probe = Some(lane);
        self
    }

    /// `GORCA_TEST_PLUGIN_TRAP=1`: trap the first three hook calls of each attached slot before
    /// the guest runs, exercising the real fault policy (reset, rebuild, disable after three).
    #[must_use]
    pub fn test_trap(mut self, on: bool) -> Self {
        self.test_trap = on;
        self
    }

    /// Add a WASM extension from its manifest text and component bytes.
    pub fn add_wasm(&mut self, manifest: Manifest, bytes: &[u8]) -> Result<(), String> {
        let engine = self.engine()?;
        let module =
            WasmModule::new(&engine, bytes).map_err(|e| format!("cannot load component: {e:#}"))?;
        self.push(manifest, Factory::Wasm(Arc::new(module)))
    }

    /// Add a native (linked-in) extension. The manifest must say `backend = "native"`.
    pub fn add_native(&mut self, manifest: Manifest, factory: NativeFactory) -> Result<(), String> {
        if manifest.backend != ExtBackend::Native {
            return Err(format!(
                "extension `{}`: a native factory needs `backend = \"native\"`",
                manifest.name
            ));
        }
        self.push(manifest, Factory::Native(factory))
    }

    fn push(&mut self, manifest: Manifest, factory: Factory) -> Result<(), String> {
        if self.exts.iter().any(|e| e.manifest.name == manifest.name) {
            return Err(format!("extension `{}` is already loaded", manifest.name));
        }
        if self.exts.len() >= MAX_EXTENSIONS {
            return Err(format!("more than {MAX_EXTENSIONS} extensions"));
        }
        self.exts.push(Arc::new(LoadedExt::new(manifest, factory)));
        Ok(())
    }

    /// Load every `<dir>/<name>/ext.toml` (and `<dir>/<name>.toml`). Failures are reported, not
    /// raised: one broken extension never stops the others or the core.
    pub fn load_dir(&mut self, dir: &Path) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            tracing::info!(dir = %dir.display(), "no extension directory");
            return;
        };
        let mut paths: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter_map(|p| {
                if p.is_dir() {
                    Some(p.join("ext.toml"))
                } else if p.extension().is_some_and(|e| e == "toml") {
                    Some(p)
                } else {
                    None
                }
            })
            .filter(|p| p.is_file())
            .collect();
        paths.sort();
        for path in paths {
            let report = self.load_one(&path);
            if let Err(e) = &report.result {
                tracing::warn!(path = %path.display(), "extension not loaded: {e}");
            }
            self.reports.push(report);
        }
    }

    fn load_one(&mut self, path: &Path) -> LoadReport {
        let mut report = LoadReport {
            path: path.to_owned(),
            name: None,
            result: Ok(()),
        };
        report.result = (|| {
            let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
            if meta.len() > MAX_MANIFEST_BYTES as u64 {
                return Err("manifest too large".to_owned());
            }
            let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
            let manifest = Manifest::parse(&text).map_err(|e| e.to_string())?;
            report.name = Some(manifest.name.clone());
            if self.skip.contains(&manifest.name) {
                tracing::info!(ext = %manifest.name, "extension skipped by configuration");
                return Ok(());
            }
            match manifest.backend {
                ExtBackend::Native => Err(
                    "native extensions are linked in by the daemon, not loaded from a directory"
                        .to_owned(),
                ),
                ExtBackend::Wasm => {
                    let module = manifest.module.clone().unwrap_or_default();
                    let mpath = path.parent().unwrap_or(Path::new(".")).join(module);
                    let len = std::fs::metadata(&mpath).map_err(|e| e.to_string())?.len();
                    if len > MAX_MODULE_BYTES {
                        return Err("component too large".to_owned());
                    }
                    let bytes = std::fs::read(&mpath).map_err(|e| e.to_string())?;
                    // The extension's texts are registered only once it is accepted: a
                    // duplicate, a broken or an unloadable extension never touches the registry.
                    let name = manifest.name.clone();
                    self.add_wasm(manifest, &bytes)?;
                    if let Some(ns) =
                        register_catalogs(path.parent().unwrap_or(Path::new(".")), &name)
                    {
                        self.catalogs.push(ns);
                    }
                    Ok(())
                }
            }
        })();
        report
    }

    pub fn reports(&self) -> &[LoadReport] {
        &self.reports
    }

    /// Finish: start the worker and return the host.
    pub fn build(self) -> ExtHost {
        let (tx, rx) = sync_channel(COMMAND_QUEUE);
        let sink: Arc<OnceLock<Arc<dyn ExtSink>>> = Arc::new(OnceLock::new());
        let stats = Arc::new(ExtStats::default());
        let stopping = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let rx = Arc::new(Mutex::new(rx));
        let workers = (0..WORKERS)
            .map(|_| {
                spawn_worker(
                    Arc::clone(&rx),
                    Arc::clone(&self.kv),
                    Arc::clone(&sink),
                    Arc::clone(&stopping),
                    self.probe.clone(),
                )
            })
            .collect();
        let manifests = self.exts.iter().map(|e| e.manifest.clone()).collect();
        let mut host = ExtHost {
            exts: self.exts,
            manifests,
            nodes: self.nodes,
            sink,
            kv: self.kv,
            stats,
            apps: Arc::new(RwLock::new(HashMap::new())),
            tx,
            workers: Mutex::new(workers),
            stopping,
            engine: self.engine,
            reports: self.reports,
            bind_errors: self.bind_errors,
            catalogs: self.catalogs,
            chooser_regs: Vec::new(),
            test_trap: self.test_trap,
        };
        host.chooser_regs = host.collect_chooser_sources();
        host
    }
}

fn spawn_worker(
    rx: Arc<Mutex<Receiver<Job>>>,
    kv: Arc<SettingsKv>,
    sink: Arc<OnceLock<Arc<dyn ExtSink>>>,
    stopping: Arc<std::sync::atomic::AtomicBool>,
    probe: Option<ProbeLane>,
) -> JoinHandle<()> {
    // A dedicated OS thread: commands may run for their 20 ms limit and must never occupy a
    // tokio worker or the Reader.
    #[allow(clippy::disallowed_methods)]
    std::thread::Builder::new()
        .name("gorca-ext-worker".to_owned())
        .spawn(move || {
            if let Some(p) = &probe {
                p.check_test_panic();
            }
            while !stopping.load(std::sync::atomic::Ordering::Relaxed) {
                if let Some(p) = &probe {
                    p.try_answer();
                }
                let next = rx
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .recv_timeout(WORKER_POLL);
                match next {
                    Ok(Job::Rebuild { slot, old }) => slot.rebuild(old),
                    Ok(Job::Command { slot, local }) => {
                        let r = slot.call(HookKind::Command, true, |i| i.command(local));
                        slot.end_command();
                        if let Some(api::CommandResult::Speak(segs)) = r {
                            let text =
                                gorca_core::segments_text(&segments_from_ext(slot.name(), segs));
                            if !text.is_empty()
                                && slot.allow_speech()
                                && let Some(s) = sink.get()
                            {
                                s.speak(text, true);
                            }
                        }
                    }
                    Ok(Job::ChooserPage { slot, req, reply }) => {
                        let r = slot.call(HookKind::Chooser, true, |i| i.list_page(&req));
                        let page = match r {
                            Some(reply) => api_page_to_core(reply),
                            None => ExtPageReply::Unavailable("source unavailable".to_owned()),
                        };
                        reply(page);
                    }
                    Ok(Job::ChooserAct { slot, req }) => {
                        let r = slot.call(HookKind::Chooser, true, |i| i.list_act(&req));
                        if let Some(effects) = r {
                            let effects = api_effects_to_core(effects);
                            if !effects.is_empty()
                                && let Some(s) = sink.get()
                            {
                                s.chooser_effect(effects);
                            }
                        }
                    }
                    Ok(Job::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                if let Some(p) = &probe {
                    p.try_answer();
                }
                if kv.take_dirty()
                    && let Err(e) = kv.flush()
                {
                    tracing::warn!("cannot write the extension settings: {e}");
                }
            }
            let _ = kv.flush();
        })
        .unwrap_or_else(|e| {
            tracing::error!("cannot start the extension worker: {e}");
            std::thread::spawn(|| {})
        })
}

/// The extension host. Implements the core's [`ExtSource`].
pub struct ExtHost {
    exts: Vec<Arc<LoadedExt>>,
    manifests: Vec<Manifest>,
    nodes: Arc<MirrorDirectory>,
    sink: Arc<OnceLock<Arc<dyn ExtSink>>>,
    kv: Arc<SettingsKv>,
    stats: Arc<ExtStats>,
    apps: Arc<RwLock<HashMap<AppId, Arc<AppExts>>>>,
    tx: SyncSender<Job>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    stopping: Arc<std::sync::atomic::AtomicBool>,
    engine: Option<Arc<ExtEngine>>,
    reports: Vec<LoadReport>,
    bind_errors: Vec<String>,
    /// Catalog namespaces this host registered (unregistered when it stops).
    catalogs: Vec<String>,
    /// Chooser sources enumerated once while the host is built (on the blocking extension load
    /// thread), not on the Reader lane or on every Reader restart (SF-7).
    chooser_regs: Vec<gorca_core::ChooserSourceReg>,
    /// M11 H3 fault-injection knob (see [`ExtHostBuilder::test_trap`]).
    test_trap: bool,
}

impl std::fmt::Debug for ExtHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtHost")
            .field("extensions", &self.exts.len())
            .finish_non_exhaustive()
    }
}

impl ExtHost {
    /// Start building a host that reads nodes from `nodes` (the core's mirror directory).
    pub fn builder(nodes: Arc<MirrorDirectory>) -> ExtHostBuilder {
        ExtHostBuilder {
            nodes,
            kv: Arc::new(SettingsKv::memory()),
            engine: None,
            exts: Vec::new(),
            reports: Vec::new(),
            bind_errors: Vec::new(),
            skip: Vec::new(),
            catalogs: Vec::new(),
            probe: None,
            test_trap: false,
        }
    }

    pub fn stats(&self) -> ExtStatsSnapshot {
        self.stats.snapshot()
    }

    /// Shared counters handle (faults, resets, disabled, ...) for counters.toml and diagnostics.
    pub fn stats_handle(&self) -> Arc<ExtStats> {
        Arc::clone(&self.stats)
    }

    /// Epoch ticks made by the backstop clock so far; it only runs while a WASM call is in
    /// flight, so an idle host does not advance it (tests).
    pub fn epoch_ticks(&self) -> u64 {
        self.engine.as_ref().map_or(0, |e| e.ticks_done())
    }

    pub fn reports(&self) -> &[LoadReport] {
        &self.reports
    }

    /// No slot is waiting for a replacement instance (tests and the debug probe).
    pub fn settled(&self) -> bool {
        self.read_apps()
            .values()
            .all(|a| a.slots.iter().all(|s| !s.is_rebuilding()))
    }

    /// The slots of one application (tests and the debug probe).
    pub fn slots_of(&self, app: AppId) -> Vec<Arc<Slot>> {
        self.read_apps()
            .get(&app)
            .map(|a| a.slots.clone())
            .unwrap_or_default()
    }

    pub fn extension_names(&self) -> impl Iterator<Item = &str> {
        self.manifests.iter().map(|m| m.name.as_str())
    }

    pub fn settings(&self) -> &Arc<SettingsKv> {
        &self.kv
    }

    pub fn bind_errors(&self) -> &[String] {
        &self.bind_errors
    }

    /// The extension commands and their default chords, to merge into the keymap compiler
    /// (`ExtCommands::install`). Registration problems (a bad default chord) are returned with
    /// the registry: the command still exists, only its default binding is lost.
    pub fn commands(&self) -> (ExtCommands, Vec<String>) {
        let mut reg = ExtCommands::new();
        let mut problems = self.bind_errors.clone();
        for m in &self.manifests {
            let prefix = m.name.replace('-', "_");
            for k in &m.keymap {
                let name = format!("ext.{prefix}.{}", k.command.replace('-', "_"));
                let spec = ExtCmdSpec {
                    name: name.clone(),
                    ext: m.name.clone(),
                    local: k.local_id,
                    help: help_text(&m.name, &k.help),
                    contexts: ContextMask::of(&k.contexts),
                    max_press: k.max_press,
                    interrupts: k.interrupts,
                };
                if let Err(e) = reg.register(spec) {
                    problems.push(format!("{}: {e}", m.name));
                    continue;
                }
                if let (Some(chord), Some(ctx)) = (&k.chord, k.contexts.first())
                    && let Err(e) = reg.bind(*ctx, chord, &name)
                {
                    problems.push(format!("{}: {e}", m.name));
                }
            }
        }
        (reg, problems)
    }

    fn read_apps(&self) -> std::sync::RwLockReadGuard<'_, HashMap<AppId, Arc<AppExts>>> {
        self.apps.read().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for ExtHost {
    fn drop(&mut self) {
        let st = self.stats.snapshot();
        if st.busy_skips > 0 || st.faults > 0 || st.commands_dropped > 0 {
            tracing::info!(
                busy_skips = st.busy_skips,
                busy_suppressed = st.busy_suppressed,
                faults = st.faults,
                commands_dropped = st.commands_dropped,
                "extension host stopped"
            );
        }
        for ns in &self.catalogs {
            gorca_i18n::ext::unregister_extension(ns);
        }
        // The apps hold clones of the sender, so the queue cannot close by itself: ask the worker
        // to stop. It flushes the settings on the way out.
        self.stopping
            .store(true, std::sync::atomic::Ordering::Relaxed);
        for _ in 0..WORKERS {
            let _ = self.tx.try_send(Job::Stop);
        }
        let handles =
            std::mem::take(&mut *self.workers.lock().unwrap_or_else(PoisonError::into_inner));
        for h in handles {
            let _ = h.join();
        }
    }
}

impl ExtSource for ExtHost {
    fn attach(&self, app: AppId, info: &AppInfo) -> Option<Arc<dyn AppExt>> {
        let matching = order_matching(&self.manifests, info, None);
        let previous = self.read_apps().get(&app).cloned();
        let mut slots = Vec::new();
        for m in matching {
            let Some(idx) = self.manifests.iter().position(|x| std::ptr::eq(x, m)) else {
                continue;
            };
            let ext = Arc::clone(&self.exts[idx]);
            // A re-announced application keeps its slot, and with it its strikes: re-attaching
            // must not be a way to reset the fault accounting.
            if let Some(old) = &previous
                && let Some(s) = old.slots.iter().find(|s| s.name() == m.name)
            {
                slots.push(Arc::clone(s));
                continue;
            }
            if ext.is_disabled() {
                self.stats
                    .attach_skipped
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            let shared = Arc::new(InstShared::new(
                Arc::from(m.name.as_str()),
                app,
                m.capabilities,
                Arc::clone(&self.nodes),
                Arc::clone(&self.sink),
                Arc::clone(&self.kv),
            ));
            if self.test_trap {
                // Three injected faults are enough for the slot to disable (three resets in 60 s)
                // while leaving the host and the reader in-process.
                shared.arm_test_trap(3);
            }
            let label: Arc<str> = Arc::from(&*info.app_name);
            match Slot::new(
                ext,
                shared,
                label,
                Arc::clone(&self.stats),
                Arc::clone(&self.sink),
                self.tx.clone(),
            ) {
                Ok(s) => slots.push(s),
                Err(e) => tracing::warn!(ext = %m.name, "not attached: {e}"),
            }
        }
        if slots.is_empty() {
            self.apps
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&app);
            return None;
        }
        self.stats
            .attached
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let ae = Arc::new(AppExts {
            slots,
            tx: self.tx.clone(),
            stats: Arc::clone(&self.stats),
        });
        self.apps
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(app, Arc::clone(&ae));
        Some(ae)
    }

    fn detach(&self, app: AppId) {
        self.apps
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&app);
    }

    fn for_app(&self, app: AppId) -> Option<Arc<dyn AppExt>> {
        let g = self.read_apps();
        let ae = g.get(&app)?;
        Some(Arc::clone(ae) as Arc<dyn AppExt>)
    }

    fn set_sink(&self, sink: Arc<dyn ExtSink>) {
        let _ = self.sink.set(sink);
    }

    fn chooser_sources(&self) -> Vec<gorca_core::ChooserSourceReg> {
        self.chooser_regs.clone()
    }
}

impl ExtHost {
    /// Enumerate every chooser source once, at host build time. The source factories stay
    /// cheap: page requests go to the extension's live app slot through the bounded worker
    /// queue (SF-7). The transient instance reads only the source descriptors (`list_sources`);
    /// no extension code runs on the Reader lane.
    fn collect_chooser_sources(&self) -> Vec<gorca_core::ChooserSourceReg> {
        let mut out = Vec::new();
        for ext in &self.exts {
            if !ext.manifest.hooks.contains(HookSet::CHOOSER) || ext.is_disabled() {
                continue;
            }
            let shared = Arc::new(InstShared::new(
                Arc::from(ext.manifest.name.as_str()),
                AppId {
                    connector: gorca_model::ConnectorId(0),
                    serial: 0,
                },
                ext.manifest.capabilities,
                Arc::clone(&self.nodes),
                Arc::clone(&self.sink),
                Arc::clone(&self.kv),
            ));
            let mut inst = match ext.create(&shared) {
                Ok(i) => i,
                Err(e) => {
                    tracing::warn!(ext = %ext.manifest.name, "chooser sources unavailable: {e}");
                    continue;
                }
            };
            let sources = match inst.list_sources() {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(ext = %ext.manifest.name, "chooser sources failed: {e}");
                    continue;
                }
            };
            let ext_name: Arc<str> = Arc::from(ext.manifest.name.as_str());
            for src in sources.into_iter().take(MAX_CHOOSER_SOURCES_PER_EXT) {
                let source_name = crate::chooser::clean_chars(&src.name, MAX_CHOOSER_NAME_CHARS);
                if source_name.is_empty() {
                    tracing::warn!(ext = %ext.manifest.name, "chooser source with an empty name skipped");
                    continue;
                }
                let fallback = gorca_core::chooser::ChooserTitle::text(
                    Arc::<str>::from(source_name.as_str()),
                    None,
                );
                let title = ext_title(&ext_name, &src.title, fallback);
                let categories: Vec<gorca_core::chooser::Category> = src
                    .categories
                    .into_iter()
                    .take(MAX_CHOOSER_CATEGORIES)
                    .map(|c| {
                        let ct = ext_title(&ext_name, &c.title, title.clone());
                        gorca_core::chooser::Category::new(gorca_core::chooser::CatId(c.id), ct)
                    })
                    .collect();
                let port = Arc::new(HostChooserPort::new(
                    Arc::clone(&ext_name),
                    Arc::clone(&self.apps),
                    self.tx.clone(),
                ));
                let make_ext = Arc::clone(&ext_name);
                let make_source: Arc<str> = Arc::from(source_name.as_str());
                let make_port =
                    Arc::clone(&port) as Arc<dyn gorca_core::chooser::ext::ExtChooserPort>;
                let reg = gorca_core::ChooserSourceReg::new(source_name, move || {
                    Box::new(crate::chooser::ExtChooserSource::new(
                        Arc::clone(&make_ext),
                        Arc::clone(&make_source),
                        title.clone(),
                        categories.clone(),
                        Arc::clone(&make_port),
                    ))
                });
                out.push(reg);
            }
        }
        out
    }
}

/// The extensions that matched one application.
pub struct AppExts {
    slots: Vec<Arc<Slot>>,
    tx: SyncSender<Job>,
    stats: Arc<ExtStats>,
}

impl std::fmt::Debug for AppExts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppExts")
            .field("slots", &self.slots)
            .finish_non_exhaustive()
    }
}

impl AppExts {
    /// The slots, in manifest order (tests and the debug probe).
    pub fn slots(&self) -> &[Arc<Slot>] {
        &self.slots
    }
}

/// The core's policy view as an extension sees it (name and description clipped like a node's).
/// The core withheld a secret field's text already (`ExtNode::new`).
pub(crate) fn policy_view_to_ext(v: &PolicyView<'_>) -> api::PolicyView {
    let clip = |s: &str| s.chars().take(MAX_NODE_TEXT_CHARS).collect::<String>();
    api::PolicyView {
        moment: match v.moment {
            PolicyMoment::Focus => api::PolicyMoment::Focus,
            PolicyMoment::Value => api::PolicyMoment::Value,
            PolicyMoment::Activate => api::PolicyMoment::Activate,
            PolicyMoment::Showing => api::PolicyMoment::Showing,
        },
        role: v.role.code(),
        flags: v.flags,
        name: v.name.map(clip),
        description: v.description.map(clip),
        range: v
            .range
            .map(|(current, min, max)| api::Range { current, min, max }),
    }
}

fn present_reason(ctx: PresentContext) -> api::PresentReason {
    match ctx {
        PresentContext::Focus | PresentContext::SelectedItem => api::PresentReason::Focus,
    }
}

/// Whether a busy slot may repeat its last decision for events of `kind`. Only the high-rate
/// kinds (properties, children, text, caret, selection) qualify: one decision stands for a
/// burst of near-identical events. Focus, window, announcement and removal events are discrete
/// and unrelated to the previous one, so a repeated suppress would silence an unrelated change
/// (or turn a rewrite into silence); they pass through to the core's own speech.
pub(crate) fn repeats_when_busy(kind: usize) -> bool {
    matches!(kind, 1..=5)
}

/// Index of the event's kind, for the slot's per-kind last decision.
fn event_kind(e: &api::Event) -> usize {
    match e {
        api::Event::FocusChanged(_) => 0,
        api::Event::PropertiesChanged(..) => 1,
        api::Event::ChildrenChanged(_) => 2,
        api::Event::TextChanged(_) => 3,
        api::Event::CaretMoved(..) => 4,
        api::Event::SelectionChanged(_) => 5,
        api::Event::Announcement(_) => 6,
        api::Event::WindowActivated(_) => 7,
        api::Event::NodeRemoved(_) => 8,
    }
}

impl AppExt for AppExts {
    fn on_event(&self, ev: &NodeEvent) -> ExtVerdict {
        let Some(e) = event_to_ext(ev) else {
            return ExtVerdict::Pass;
        };
        let mut verdict = ExtVerdict::Pass;
        for slot in &self.slots {
            if !slot.manifest().hooks.contains(HookSet::ON_EVENT) {
                continue;
            }
            let kind = event_kind(&e);
            let v = match slot.call_outcome(HookKind::OnEvent, false, |i| i.on_event(&e)) {
                Outcome::Done(api::EventVerdict::Suppress) => {
                    slot.record_decision(kind, Decision::Consume);
                    ExtVerdict::Suppress
                }
                Outcome::Done(api::EventVerdict::Rewrite(s)) => {
                    slot.record_decision(kind, Decision::Consume);
                    // Over its speech budget the rewrite still consumes the event, silently.
                    if slot.allow_speech() {
                        ExtVerdict::Replace(segments_from_ext(slot.name(), s))
                    } else {
                        ExtVerdict::Suppress
                    }
                }
                Outcome::Done(api::EventVerdict::ReEvaluate) => ExtVerdict::ReEvaluate,
                Outcome::Done(api::EventVerdict::Pass) => {
                    slot.record_decision(kind, Decision::Pass);
                    ExtVerdict::Pass
                }
                Outcome::Busy => {
                    // See `Decision`: repeat the last decision, for high-rate kinds only.
                    if repeats_when_busy(kind) && slot.last_decision(kind) == Decision::Consume {
                        self.stats
                            .busy_suppressed
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        ExtVerdict::Suppress
                    } else {
                        ExtVerdict::Pass
                    }
                }
                Outcome::Unavailable => ExtVerdict::Pass,
            };
            verdict = verdict.then(v);
            if verdict != ExtVerdict::Pass {
                break;
            }
        }
        verdict
    }

    fn present(&self, node: &ExtNode, ctx: PresentContext, epoch: u64) -> Option<Vec<Segment>> {
        let mut converted = None;
        for slot in &self.slots {
            if !slot.manifest().hooks.contains(HookSet::PRESENT) {
                continue;
            }
            let n = converted.get_or_insert_with(|| node_to_ext(node));
            let pctx = api::PresentCtx {
                epoch,
                reason: present_reason(ctx),
            };
            // Never block the Reader: a busy slot is "no opinion".
            if let Some(Some(segs)) = slot.call(HookKind::Present, false, |i| i.present(n, pctx)) {
                let segs = segments_from_ext(slot.name(), segs);
                if !segs.is_empty() {
                    return Some(segs);
                }
            }
        }
        None
    }

    fn policy(&self, view: &PolicyView<'_>) -> Option<PolicyVerdict> {
        let mut converted = None;
        for slot in &self.slots {
            if !slot.manifest().hooks.contains(HookSet::POLICY) {
                continue;
            }
            let f = converted.get_or_insert_with(|| policy_view_to_ext(view));
            // Never block the Reader: a busy or faulted slot is "no opinion".
            let Some(v) = slot.call(HookKind::Policy, false, |i| i.policy(f)) else {
                continue;
            };
            match v {
                api::PolicyVerdict::Defer => {}
                api::PolicyVerdict::Silence => return Some(PolicyVerdict::Silence),
                api::PolicyVerdict::Notice => return Some(PolicyVerdict::Notice),
                api::PolicyVerdict::Value(t) => {
                    let t = gorca_i18n::ext::resolve_for(&t, gorca_i18n::language(), slot.name());
                    let t: String = t.chars().take(MAX_SEGMENT_CHARS).collect();
                    if !t.is_empty() {
                        return Some(PolicyVerdict::Value(t));
                    }
                }
                api::PolicyVerdict::Say(s) => {
                    let segs = segments_from_ext(slot.name(), s);
                    if !segs.is_empty() {
                        return Some(PolicyVerdict::Say(segs));
                    }
                }
            }
        }
        None
    }

    fn notice(&self, n: &NoticeFacts<'_>) {
        let notice = api::Notice {
            role: n.role.code(),
            app_name: n.app_name.map(str::to_owned),
            texts: n.texts.iter().map(ToString::to_string).collect(),
        };
        for slot in &self.slots {
            if !slot.manifest().hooks.contains(HookSet::CHOOSER) {
                continue;
            }
            // Inline on the Reader: never block. A notice that finds the slot busy or
            // unavailable is skipped and counted (`notices_skipped`); notices are best effort
            // and must never wait on an extension's command or rebuild.
            match slot.call_outcome(HookKind::Notice, false, |i| i.notice(&notice)) {
                Outcome::Done(()) => {}
                Outcome::Busy | Outcome::Unavailable => {
                    self.stats
                        .notices_skipped
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
    }

    fn terminal(
        &self,
        cfg: &api::terminal::TermConfig,
    ) -> Option<Box<dyn gorca_core::TermSession>> {
        // The first extension of this application that declares the `terminal` interface and is
        // still alive. A disabled slot is no policy at all (the Reader falls back to the core).
        let slot = self.slots.iter().find(|s| {
            s.manifest().hooks.contains(HookSet::TERMINAL)
                && s.health() == crate::health::InstanceHealth::Active
        })?;
        Some(Box::new(crate::term::HostTermSession::new(
            Arc::clone(slot),
            cfg.clone(),
        )))
    }

    fn command(&self, ext: &str, local: u32) {
        let Some(slot) = self
            .slots
            .iter()
            .find(|s| s.name() == ext && s.manifest().hooks.contains(HookSet::COMMAND))
        else {
            return;
        };
        if !slot.begin_command() {
            self.stats
                .commands_dropped
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        match self.tx.try_send(Job::Command {
            slot: Arc::clone(slot),
            local,
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                slot.end_command();
                self.stats
                    .commands_dropped
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

/// The largest catalog file read from an extension directory.
const MAX_CATALOG_BYTES: u64 = gorca_i18n::ext::MAX_CATALOG_BYTES as u64;

/// Read a catalog file without ever blocking or reading without bound: the file is opened
/// non-blocking (a FIFO or device cannot hang the open), must be a regular file, and at most
/// [`MAX_CATALOG_BYTES`] are read; a larger file is refused. `None` for anything else.
pub(crate) fn read_catalog_file(path: &Path) -> Option<String> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() {
        tracing::warn!(path = %path.display(), "extension catalog is not a regular file; skipped");
        return None;
    }
    if meta.len() > MAX_CATALOG_BYTES {
        tracing::warn!(path = %path.display(), "extension catalog too large; skipped");
        return None;
    }
    let mut buf = Vec::new();
    f.take(MAX_CATALOG_BYTES + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_CATALOG_BYTES {
        tracing::warn!(path = %path.display(), "extension catalog too large; skipped");
        return None;
    }
    String::from_utf8(buf).ok()
}

/// Register the message catalogs of an accepted extension: `<dir>/i18n/<lang>.msg` for every
/// language the core has a catalog for. A missing or broken file is skipped (the extension then
/// speaks its English text, or the key). A namespace that is already taken is refused: an
/// extension never replaces the core's or another extension's texts. Returns the namespace when
/// it was registered, so that the host can unregister it when it stops.
fn register_catalogs(dir: &Path, ns: &str) -> Option<String> {
    let texts: Vec<(gorca_i18n::Lang, String)> = gorca_i18n::Lang::ALL
        .into_iter()
        .filter_map(|lang| {
            let path = dir.join("i18n").join(format!("{}.msg", lang.code()));
            read_catalog_file(&path).map(|t| (lang, t))
        })
        .collect();
    if texts.is_empty() {
        return None;
    }
    let files: Vec<(gorca_i18n::Lang, &str)> =
        texts.iter().map(|(l, t)| (*l, t.as_str())).collect();
    match gorca_i18n::ext::register_extension(ns, &files) {
        Ok(errs) => {
            for e in errs {
                tracing::warn!(ext = ns, "extension catalog: {e}");
            }
            Some(ns.to_owned())
        }
        Err(e) => {
            // Expected for the first-party extensions: the daemon registered their embedded copy.
            tracing::info!(ext = ns, "extension catalog not registered: {e}");
            None
        }
    }
}

/// The learn-mode description of an extension command: a catalog key of the extension
/// (lower-case kebab) becomes a message reference resolved in the UI language; any other text is
/// a literal (accepted until WIT 1.0, ADR-0010).
fn help_text(ns: &str, help: &str) -> String {
    let key = !help.is_empty()
        && help.split('-').all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        });
    if key {
        gorca_i18n::ext::encode(ns, help, &[])
    } else {
        help.to_owned()
    }
}

#[cfg(test)]
mod busy_tests {
    use super::{event_kind, repeats_when_busy};
    use gorca_ext_api as api;

    #[test]
    fn only_high_rate_kinds_repeat_a_decision_while_busy() {
        let k = (1, 1);
        for (e, repeats) in [
            (api::Event::FocusChanged(k), false),
            (api::Event::PropertiesChanged(k, 0), true),
            (api::Event::ChildrenChanged(k), true),
            (api::Event::TextChanged(k), true),
            (api::Event::CaretMoved(k, 0), true),
            (api::Event::SelectionChanged(k), true),
            (api::Event::Announcement(String::new()), false),
            (api::Event::WindowActivated(k), false),
            (api::Event::NodeRemoved(k), false),
        ] {
            assert_eq!(repeats_when_busy(event_kind(&e)), repeats, "{e:?}");
        }
    }
}

#[cfg(test)]
mod chooser_title_tests {
    use super::{ExtHost, Manifest};
    use crate::chooser::{
        MAX_CHOOSER_CATEGORIES, MAX_CHOOSER_SOURCES_PER_EXT, MAX_EXT_PAGE_LABEL_CHARS,
    };
    use gorca_core::{ExtSource, MirrorDirectory};
    use gorca_ext_api as api;
    use gorca_i18n::Lang;
    use std::sync::Arc;

    struct Hostile;

    impl api::Hooks for Hostile {
        fn list_sources(&mut self) -> Vec<api::ListSourceInfo> {
            let mut sources = Vec::new();
            let mut raw_cats = Vec::new();
            raw_cats.push(api::ListCategory {
                id: 0,
                title: gorca_i18n::ext::encode("other-ext", "secret", &[]),
            });
            raw_cats.push(api::ListCategory {
                id: 1,
                title: format!("\u{7}  {}", "c".repeat(MAX_EXT_PAGE_LABEL_CHARS + 100)),
            });
            for i in 2..(MAX_CHOOSER_CATEGORIES + 10) {
                raw_cats.push(api::ListCategory {
                    id: u32::try_from(i).unwrap_or(u32::MAX),
                    title: format!("cat {i}"),
                });
            }
            sources.push(api::ListSourceInfo {
                name: " first\n".to_owned(),
                title: gorca_i18n::ext::encode("other-ext", "secret", &[]),
                categories: raw_cats,
            });
            sources.push(api::ListSourceInfo {
                name: "own".to_owned(),
                title: gorca_i18n::ext::encode("ext-hostile", "title", &[]),
                categories: vec![api::ListCategory {
                    id: 0,
                    title: format!("{}x", "z".repeat(1000)),
                }],
            });
            for i in 2..(MAX_CHOOSER_SOURCES_PER_EXT + 8) {
                sources.push(api::ListSourceInfo {
                    name: format!("s{i}"),
                    title: format!("title {i}"),
                    categories: vec![api::ListCategory {
                        id: 0,
                        title: "all".to_owned(),
                    }],
                });
            }
            sources
        }
    }

    #[test]
    fn source_and_category_counts_and_titles_are_bounded() {
        gorca_i18n::ext::register("ext-hostile", Lang::En, "title = Hostile title\n");
        let mut b = ExtHost::builder(Arc::new(MirrorDirectory::new()));
        let manifest =
            Manifest::parse("name = \"ext-hostile\"\nbackend = \"native\"\nhooks = [\"chooser\"]")
                .expect("manifest");
        b.add_native(manifest, Arc::new(|| Box::new(Hostile)))
            .expect("add native");
        let host = b.build();
        let regs = host.chooser_sources();
        assert_eq!(regs.len(), MAX_CHOOSER_SOURCES_PER_EXT);
        assert_eq!(&*regs[0].name, "first", "source name sanitized");
        let first = (regs[0].make)();
        assert_eq!(first.title().rendered(Lang::En).as_ref(), "first");
        let cats = first.categories();
        assert_eq!(cats.len(), MAX_CHOOSER_CATEGORIES);
        assert_eq!(
            cats[0].title.rendered(Lang::En).as_ref(),
            "first",
            "a foreign reference falls back to the source title"
        );
        let cat1 = cats[1].title.rendered(Lang::En);
        assert_eq!(
            cat1.chars().count(),
            gorca_core::chooser::MAX_CHOOSER_TITLE_CHARS
        );
        assert!(cat1.starts_with('c'));
        assert!(!cat1.chars().any(char::is_control));

        let own = (regs[1].make)();
        assert_eq!(own.title().rendered(Lang::En).as_ref(), "Hostile title");
        assert_eq!(own.title().rendered(Lang::Ru).as_ref(), "Hostile title");
        let own_cat = own.categories()[0].title.rendered(Lang::En);
        assert_eq!(
            own_cat.chars().count(),
            gorca_core::chooser::MAX_CHOOSER_TITLE_CHARS
        );
    }
}

#[cfg(test)]
mod catalog_file_tests {
    use super::{MAX_CATALOG_BYTES, read_catalog_file};

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("gorca-catfile-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_regular_file_is_read_and_an_oversized_one_refused() {
        let d = dir("size");
        std::fs::write(d.join("ok.msg"), "a = b\n").unwrap();
        assert_eq!(
            read_catalog_file(&d.join("ok.msg")).as_deref(),
            Some("a = b\n")
        );
        let big = "#".repeat(usize::try_from(MAX_CATALOG_BYTES).unwrap() + 1);
        std::fs::write(d.join("big.msg"), big).unwrap();
        assert_eq!(read_catalog_file(&d.join("big.msg")), None);
        assert_eq!(read_catalog_file(&d.join("missing.msg")), None);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_fifo_is_refused_without_blocking() {
        let d = dir("fifo");
        let p = d.join("en.msg");
        let ok = std::process::Command::new("mkfifo")
            .arg(&p)
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            assert_eq!(read_catalog_file(&p), None);
        }
        let _ = std::fs::remove_dir_all(d);
    }
}
