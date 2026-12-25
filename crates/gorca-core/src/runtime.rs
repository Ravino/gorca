// SPDX-License-Identifier: GPL-3.0-or-later
//! Core entry point and structured concurrency root.
//!
//! [`Core::run`] owns every task of the engine (a [`TaskSet`] under one `CancellationToken`) and
//! the Reader lane thread:
//!
//! ```text
//! connector --announce--> [registrar service] --spawns--> [app actor task] (1 per app)
//!                                                              | focus lane (bounded)
//!                                                              v
//!                         [reader lane thread] <-- replies -- [fetch dispatcher] --> connector
//!                                |  SpeechIntent (epoch-tagged)         (deadline on every request)
//!                                v
//!                            SpeechOut (the speech lane)
//! ```
//!
//! Nothing here awaits an application: the Reader never awaits anything but its own inbox, the
//! fetch dispatcher awaits connector replies only under a deadline (`request`), and results come
//! back to the Reader as epoch-tagged messages (R3, E-3).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use gorca_config::Settings;
use gorca_connector_api::{
    AppRegistrar, BackendError, BackendOp, BackendReply, BackendRequest, RefusalReason,
    RegistrarError, RegistrarRequest, ScopeRegistry, SourcePreference, registrar_channel, request,
};
use gorca_ingress::{GLOBAL_SLOT_BUDGET, IngressConfig, SlotBudget};
use gorca_input_api::{GrabSet, LaneLinks};
use gorca_mirror::driver::GlobalRate;
use gorca_mirror::fill::{FillOp, FillPolicy, NullPolicy};
use gorca_mirror::limits::FILL_RATE_GLOBAL;
use gorca_mirror::{FillLimits, MirrorBudget, mirror_for};
use gorca_model::{
    AppId, ConnectorId, ConnectorKind, Epoch, Lookup, NodeKey, NodeSnapshot, PropMask, ReqId,
    Utterance,
};
use gorca_rt::{
    BudgetClass, CancellationToken, Clock, Deadline, EpochCell, FocusedApp, Lane, TaskExit,
    TaskSet, mpsc, spawn_lane, watch,
};
use tokio::task::JoinSet;

use crate::app_actor::{
    AppActor, FILL_QUEUE, FillMsg, ReaderLinks, TextLink, WebLink, app_is_sensitive,
    info_is_placeholder,
};
use crate::browse::commands::WebEffect;
use crate::commands::{ConfigRequest, DaemonRequest, SourceDirectory, SpeechCtl, StartupNotice};
use crate::directory::MirrorDirectory;
use crate::doc_actor::{DocCounters, DocCtl, DocDirectory, DocNotice, SelOutcome, WebJoin};
use crate::doc_registry::{HubCfg, HubMsg, HubTx, hub_channel, run_hub};
use crate::ext::ChooserSourceReg;
use crate::fact_runtime::{FactEngine, FactRuntime, WakeGuard, app_scope};
use crate::health::{AppHealth, HealthEffect, HealthMsg};
use crate::mode::ModeKeys;
use crate::present::PresentLog;
use crate::reader::{
    FetchKind, FocusLaneMsg, QueryReply, Reader, ReaderEffect, ReaderMsg, ReaderSenders,
    reader_channels,
};
use gorca_doc_source_api::{Activity, DocSourceFactory};

/// Where utterances go. Implemented by the speech lane (`gorca-speech`), wired by the daemon.
/// Both methods must return immediately (S-3).
pub trait SpeechOut: Send + Sync + 'static {
    /// An epoch-tagged utterance. Never blocks.
    fn submit(&self, utterance: Utterance);
    /// One preview utterance spoken with a named voice for this utterance only.
    fn submit_preview(&self, utterance: Utterance, _voice: Option<std::sync::Arc<str>>) {
        self.submit(utterance);
    }
    /// A chunk of a say-all reading: `first` interrupts like any utterance, the others queue
    /// behind it, and the progress of each is reported. Defaults to a plain submit.
    fn submit_say_all(&self, utterance: Utterance, _first: bool) {
        self.submit(utterance);
    }
    /// The `EpochCell` advanced: wake the speech lane so it cancels stale speech (E-2).
    fn notify_epoch(&self);
    /// Speech control, ordered with utterances (ADR-0005 6.2). Never blocks.
    fn control(&self, _ctl: SpeechCtl) {}
}

/// Discards everything (tests, `--speech=none`).
#[derive(Debug, Default)]
pub struct NullSpeech;

impl SpeechOut for NullSpeech {
    fn submit(&self, _utterance: Utterance) {}
    fn notify_epoch(&self) {}
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CoreConfig {
    /// How long tasks get to finish after shutdown before they are aborted.
    pub shutdown_grace: Duration,
    /// Global ingress slot budget shared by all applications (ADR-0004 `SlotBudget`).
    pub slot_budget: usize,
    /// Reader panics tolerated within [`RESTART_WINDOW`] before the lane gives up and the core
    /// stops with [`CoreError::ReaderLaneDied`] (the process then exits non-zero and the service
    /// manager restarts it). A reader that is silently gone is worse than a restart.
    pub max_reader_restarts: usize,
    /// M-6b fallback: the cold focus fetch leaves `ATTRS` out (`GORCA_LAZY_ATTRS=1`).
    pub lazy_attrs: bool,
    /// Cross-connector owner preference on verified process identities (ADR-0014 N-4).
    pub source_preference: SourcePreference,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            shutdown_grace: Duration::from_secs(2),
            slot_budget: GLOBAL_SLOT_BUDGET,
            max_reader_restarts: MAX_READER_RESTARTS,
            lazy_attrs: false,
            source_preference: SourcePreference::default(),
        }
    }
}

/// Errors surfaced by [`Core::run`].
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum CoreError {
    /// A core task panicked; its name is reported (section 6.5: panics are contained and
    /// reported, the process continues until the supervisor decides).
    #[error("core task `{0}` panicked")]
    TaskPanicked(&'static str),
    #[error("the reader lane could not be started: {0}")]
    Lane(String),
    /// The Reader kept panicking and its lane gave up. Never stay up mute: exit so that the
    /// service manager restarts the process.
    #[error("the reader lane died after repeated panics")]
    ReaderLaneDied,
}

/// Counters, readable from any thread.
#[derive(Debug, Default)]
pub struct CoreStats {
    pub apps_announced: AtomicU64,
    pub focus_requests: AtomicU64,
    pub fetch_ok: AtomicU64,
    pub fetch_timeout: AtomicU64,
    pub fetch_failed: AtomicU64,
    pub fetch_refused: AtomicU64,
    pub stale_dropped: AtomicU64,
    pub utterances: AtomicU64,
    /// Cues handed to the cue sink.
    pub cues: AtomicU64,
    pub reader_restarts: AtomicU64,
    /// Ingress records of the focused application coalesced into an existing slot (superseded
    /// before the app actor pumped).
    pub coalesced: AtomicU64,
    /// Source announcements accepted (total and per connector kind).
    pub sources_announced: AtomicU64,
    pub sources_announced_atspi: AtomicU64,
    pub sources_announced_accesskit: AtomicU64,
    /// Accurate announcements deduplicated onto another owner (total and per requester kind).
    pub sources_deduped: AtomicU64,
    pub sources_deduped_atspi: AtomicU64,
    pub sources_deduped_accesskit: AtomicU64,
    /// Lower-preference owners preempted by the preferred source.
    pub sources_preempted: AtomicU64,
    /// Policy refusals (unverified non-preferred, web without private-window detection).
    pub sources_unverified_refused: AtomicU64,
    pub sources_web_refused: AtomicU64,
    /// Retryable announce failures the connectors will retry.
    pub sources_retries: AtomicU64,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CoreStatsSnapshot {
    pub apps_announced: u64,
    pub focus_requests: u64,
    pub fetch_ok: u64,
    pub fetch_timeout: u64,
    pub fetch_failed: u64,
    pub fetch_refused: u64,
    pub stale_dropped: u64,
    pub utterances: u64,
    pub cues: u64,
    pub reader_restarts: u64,
    pub coalesced: u64,
    pub sources_announced: u64,
    pub sources_announced_atspi: u64,
    pub sources_announced_accesskit: u64,
    pub sources_deduped: u64,
    pub sources_deduped_atspi: u64,
    pub sources_deduped_accesskit: u64,
    pub sources_preempted: u64,
    pub sources_unverified_refused: u64,
    pub sources_web_refused: u64,
    pub sources_retries: u64,
}

impl CoreStats {
    pub fn snapshot(&self) -> CoreStatsSnapshot {
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        CoreStatsSnapshot {
            apps_announced: g(&self.apps_announced),
            focus_requests: g(&self.focus_requests),
            fetch_ok: g(&self.fetch_ok),
            fetch_timeout: g(&self.fetch_timeout),
            fetch_failed: g(&self.fetch_failed),
            fetch_refused: g(&self.fetch_refused),
            stale_dropped: g(&self.stale_dropped),
            utterances: g(&self.utterances),
            cues: g(&self.cues),
            reader_restarts: g(&self.reader_restarts),
            coalesced: g(&self.coalesced),
            sources_announced: g(&self.sources_announced),
            sources_announced_atspi: g(&self.sources_announced_atspi),
            sources_announced_accesskit: g(&self.sources_announced_accesskit),
            sources_deduped: g(&self.sources_deduped),
            sources_deduped_atspi: g(&self.sources_deduped_atspi),
            sources_deduped_accesskit: g(&self.sources_deduped_accesskit),
            sources_preempted: g(&self.sources_preempted),
            sources_unverified_refused: g(&self.sources_unverified_refused),
            sources_web_refused: g(&self.sources_web_refused),
            sources_retries: g(&self.sources_retries),
        }
    }
}

fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

/// What the dispatcher needs to talk to one app.
#[derive(Clone, Debug)]
struct AppHandle {
    requests: mpsc::Sender<BackendRequest>,
    health: mpsc::Sender<HealthMsg>,
    /// `AppHealth::admits_requests`, published by the app actor (I-4).
    admits: Arc<AtomicBool>,
    /// Reader demands and Reader fetch replies for the app actor's fill driver.
    fill: mpsc::Sender<FillMsg>,
    /// X-5 sensitive-app latch; set by the app actor and by the fetch dispatcher, sticky.
    sensitive: Arc<AtomicBool>,
    /// The current application identity, updated by the app actor on every `Appeared`.
    info: Arc<ArcSwap<gorca_model::AppInfo>>,
    /// `Appeared` resolved the real identity; an unresolved placeholder is fail-closed.
    identity_resolved: Arc<AtomicBool>,
    /// ADR-0002 X-10: private/incognito browser window frames, shared with the fetch dispatcher
    /// so a direct fetch into one is fail-closed before the app mirror's subtree mark lands.
    private_windows: Arc<std::sync::Mutex<std::collections::HashSet<NodeKey>>>,
}

/// The cancellation and exit signal of one app actor (S-1): preemption/retire waits for the
/// old actor's cleanup (bounded) before removing its directory entry and sending `AppGone`.
struct AppToken {
    cancel: CancellationToken,
    /// Set before cancelling: the old actor refuses further directory writes and Reader events.
    retired: Arc<AtomicBool>,
    /// Resolves when the actor task (its cleanup included) has exited or been dropped.
    exited: tokio::sync::oneshot::Receiver<()>,
}

/// Lock-free app table, copy-on-write like the mirror directory.
#[derive(Debug, Default)]
struct AppDirectory {
    apps: ArcSwap<HashMap<AppId, AppHandle>>,
}

impl AppDirectory {
    fn insert(&self, app: AppId, h: &AppHandle) {
        self.apps.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            next.insert(app, h.clone());
            next
        });
    }

    fn remove(&self, app: AppId) {
        self.apps.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            next.remove(&app);
            next
        });
    }

    fn get(&self, app: AppId) -> Option<AppHandle> {
        self.apps.load().get(&app).cloned()
    }

    fn all(&self) -> Vec<AppId> {
        self.apps.load().keys().copied().collect()
    }
}

/// A request from the Reader lane to the dispatcher.
#[derive(Copy, Clone, Debug)]
struct FetchJob {
    node: NodeKey,
    mask: PropMask,
    class: BudgetClass,
    epoch: Epoch,
    kind: FetchKind,
    /// The app's mirror write sequence when the Reader asked (late-reply rules).
    issued_at: u64,
}

const FETCH_QUEUE: usize = 64;
const MAX_FETCHES_IN_FLIGHT: usize = 64;
/// Health timer of an app actor; also drives `Hung` probes.
const HEALTH_TICK: Duration = Duration::from_millis(250);
const HEALTH_QUEUE: usize = 32;
const REGISTRAR_QUEUE: usize = 64;
/// Bound on waiting for a preempted/retired app actor to finish its cleanup (S-1). A pump is
/// bounded; a stuck actor must not stall the registrar or the new owner's announcement.
const ACTOR_EXIT_TIMEOUT: Duration = Duration::from_millis(500);
const CONFIG_QUEUE: usize = 16;
/// Supervisor requests from the Reader (rare: a diagnostics bundle, leaving safe mode).
const DAEMON_QUEUE: usize = 16;
/// Prewarm requests leave this many slots free for the requests that matter (a save is never
/// dropped for a prewarm, R-5).
const CONFIG_RESERVED: usize = 8;

struct Shared {
    epoch: Arc<EpochCell>,
    focused: Arc<FocusedApp>,
    mirrors: Arc<MirrorDirectory>,
    apps: AppDirectory,
    senders: ReaderSenders,
    speech: Arc<dyn SpeechOut>,
    /// Where non-speech cues go (the silent placeholder until sounds exist).
    cues: Arc<dyn gorca_output_api::CueSink>,
    stats: Arc<CoreStats>,
    clock: Clock,
    next_req: Arc<AtomicU64>,
    /// Lane cells shared with the input pump (keymap, settings, grab view, Reader ack).
    links: Arc<LaneLinks>,
    /// Effective settings, written by the Reader.
    settings: Arc<ArcSwap<Settings>>,
    /// The published profile snapshot (ADR-0016 SS-1): the Reader writes it, the document
    /// registry and the other resolvers read it.
    profiles: Arc<gorca_config::profiles::ProfileCell>,
    /// The grab set (with its lookup context) the keyboard source should apply; latest wins.
    grabs: Arc<watch::Sender<GrabSet>>,
    config: mpsc::Sender<ConfigRequest>,
    /// Supervisor requests from the Reader (diagnostics, leaving safe mode).
    daemon: mpsc::Sender<DaemonRequest>,
    /// Startup notices the Reader speaks after the first settings snapshot.
    startup_notices: Vec<StartupNotice>,
    /// Startup onboarding decision (ADR-0012 §2.9): tutorial, what's new, or none.
    onboarding_boot: crate::onboarding::OnboardingBoot,
    /// Shared with the speech viewer: ids that must never be shown (ADR-0011 §2.6).
    viewer_gate: Arc<crate::viewer::ViewerGate>,
    /// In-memory presentation ring sink for the diagnostics bundle.
    presentation: Option<Arc<dyn crate::present::PresentationSink>>,
    /// Probe lane answering liveness probes on the reader loop (M11).
    reader_probe: Option<gorca_rt::ProbeLane>,
    /// Builds the fill policy of each new app (R0 unless the daemon chooses another).
    policy: Arc<dyn Fn() -> Box<dyn FillPolicy> + Send + Sync>,
    limits: FillLimits,
    mirror_budget: Arc<MirrorBudget>,
    global_rate: Arc<GlobalRate>,
    present_log: Option<Arc<PresentLog>>,
    sources: Arc<SourceDirectory>,
    /// The process-wide M23-0 fact-source runtime shared by every writer.
    facts: FactEngine,
    web: WebShared,
    /// Text events the app actors could not queue for the Reader (ADR-0007 EV-5).
    text_dropped: Arc<AtomicU64>,
    lazy_attrs: bool,
    /// The extension host (ADR-0001 section 10), when the daemon wires one.
    ext: Option<Arc<dyn crate::ExtSource>>,
    /// The application policy the Reader consults (ADR-0008 W3), if the daemon installed one.
    app_policy: Option<Arc<dyn crate::builtin_ext::AppPolicy>>,
    /// The native terminal policy (ADR-0008 amendment 1), if the daemon installed one.
    term_provider: Option<Arc<dyn crate::TermProvider>>,
    /// The pointer output (ADR-0025): the GNOME Shell helper client, when the daemon wires one.
    pointer: Option<Arc<dyn gorca_output_api::PointerSink>>,
    /// The clipboard output (ADR-0021, ADR-0034 §2.6): the daemon's Shell helper sink, when wired.
    clipboard: Option<Arc<dyn crate::ClipboardSink>>,
    /// Braille output (ADR-0009 §6.1), when the daemon wires the braille service.
    braille: Option<Arc<dyn gorca_output_api::BrailleOut>>,
    /// Experimental presentation-field runtime (ADR-0036). Off unless wired by the daemon.
    representation: crate::representation::RepresentationRuntime,
    /// Local experience runtime (ADR-0039). Off unless wired by the daemon.
    experience: crate::experience::ExperienceRuntime,
    /// Content map runtime (ADR-0039 §5.3). Off unless wired by the daemon.
    map: crate::map::MapRuntime,
}

/// The document side of the core: the focus join, the directory of documents, the registry's
/// inbox and the factory that creates sources (browse mode).
struct WebShared {
    join: Arc<WebJoin>,
    docs: Arc<DocDirectory>,
    hub: HubTx,
    factory: Option<Arc<dyn DocSourceFactory>>,
    counters: Arc<DocCounters>,
    /// The plugin runtime (M18a); `None` when plugins are off.
    plugins: Option<Arc<dyn crate::plugin_port::PluginService>>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").finish_non_exhaustive()
    }
}

pub struct Core {
    cfg: CoreConfig,
    shared: Arc<Shared>,
    inbox: crate::reader::ReaderInbox,
    registrars: Vec<(ConnectorId, mpsc::Receiver<RegistrarRequest>)>,
    budget: Arc<SlotBudget>,
    config_rx: Option<mpsc::Receiver<ConfigRequest>>,
    daemon_rx: Option<mpsc::Receiver<DaemonRequest>>,
    hub_rx: Option<mpsc::Receiver<HubMsg>>,
    repr_rx: Option<mpsc::Receiver<crate::representation::ReprRequest>>,
    experience_rx: Option<mpsc::Receiver<crate::experience::ExperienceRequest>>,
    map_rx: Option<mpsc::Receiver<crate::map::MapRequest>>,
}

impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core")
            .field("cfg", &self.cfg)
            .finish_non_exhaustive()
    }
}

impl Core {
    pub fn new(cfg: CoreConfig) -> Self {
        let (senders, inbox) = reader_channels();
        let budget = SlotBudget::new(cfg.slot_budget);
        let (grabs, _) = watch::channel(GrabSet::default());
        let (config, config_rx) = mpsc::channel(CONFIG_QUEUE);
        let (daemon, daemon_rx) = mpsc::channel(DAEMON_QUEUE);
        let (hub, hub_rx) = hub_channel();
        let lazy_attrs = cfg.lazy_attrs;
        let sources = SourceDirectory::new();
        let facts = FactEngine::with_directory(false, sources.clone());
        Self {
            cfg,
            shared: Arc::new(Shared {
                epoch: Arc::new(EpochCell::new()),
                focused: Arc::new(FocusedApp::new()),
                mirrors: Arc::new(MirrorDirectory::new()),
                apps: AppDirectory::default(),
                senders,
                speech: Arc::new(NullSpeech),
                cues: Arc::new(gorca_output_api::NullCueSink::default()),
                stats: Arc::new(CoreStats::default()),
                clock: Clock::System,
                next_req: Arc::new(AtomicU64::new(1)),
                links: LaneLinks::new(),
                settings: Arc::new(ArcSwap::from_pointee(Settings::default())),
                profiles: Arc::new(gorca_config::profiles::ProfileCell::new(
                    gorca_config::profiles::initial_snapshot(),
                )),
                grabs: Arc::new(grabs),
                config,
                daemon,
                startup_notices: Vec::new(),
                onboarding_boot: crate::onboarding::OnboardingBoot::None,
                viewer_gate: Arc::new(crate::viewer::ViewerGate::new()),
                presentation: None,
                reader_probe: None,
                policy: Arc::new(|| Box::new(NullPolicy)),
                limits: FillLimits::default(),
                mirror_budget: MirrorBudget::global(),
                global_rate: GlobalRate::new(FILL_RATE_GLOBAL),
                present_log: None,
                sources: Arc::new(sources),
                facts,
                web: WebShared {
                    join: Arc::new(WebJoin::new()),
                    docs: Arc::new(DocDirectory::new()),
                    hub,
                    factory: None,
                    counters: Arc::new(DocCounters::default()),
                    plugins: None,
                },
                text_dropped: Arc::new(AtomicU64::new(0)),
                lazy_attrs,
                ext: None,
                app_policy: None,
                term_provider: None,
                pointer: None,
                clipboard: None,
                braille: None,
                representation: crate::representation::RepresentationRuntime::off(),
                experience: crate::experience::ExperienceRuntime::off(),
                map: crate::map::MapRuntime::off(),
            }),
            inbox,
            registrars: Vec::new(),
            budget,
            config_rx: Some(config_rx),
            daemon_rx: Some(daemon_rx),
            hub_rx: Some(hub_rx),
            repr_rx: None,
            experience_rx: None,
            map_rx: None,
        }
    }

    /// Wire the experimental presentation-field runtime (ADR-0036). When representation is
    /// effective on, `rx` is the single worker channel; off/safe mode passes `off()` and `None`.
    #[must_use]
    pub fn with_representation(
        mut self,
        runtime: crate::representation::RepresentationRuntime,
        rx: Option<mpsc::Receiver<crate::representation::ReprRequest>>,
    ) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.representation = runtime;
        }
        self.repr_rx = rx;
        self
    }

    /// Wire the local experience runtime (ADR-0039). When effective on, `rx` is the single
    /// supervised worker channel; off/safe mode passes `off()` and `None`.
    #[must_use]
    pub fn with_experience(
        mut self,
        runtime: crate::experience::ExperienceRuntime,
        rx: Option<mpsc::Receiver<crate::experience::ExperienceRequest>>,
    ) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.experience = runtime;
        }
        self.experience_rx = rx;
        self
    }

    /// Wire the content map runtime (ADR-0039 §5.3). When effective on, `rx` is the single
    /// supervised worker channel; off/safe mode passes `off()` and `None`.
    #[must_use]
    pub fn with_map(
        mut self,
        runtime: crate::map::MapRuntime,
        rx: Option<mpsc::Receiver<crate::map::MapRequest>>,
    ) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.map = runtime;
        }
        self.map_rx = rx;
        self
    }

    /// Install the presentation policy of the applications whose profile asks for one (the
    /// native `ext-gnome-shell` today). Call before [`Core::run`].
    #[must_use]
    pub fn with_app_policy(mut self, policy: Arc<dyn crate::builtin_ext::AppPolicy>) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.app_policy = Some(policy);
        }
        self
    }

    /// Install the native terminal policy (the `ext-vte` build the daemon links in when its
    /// component is not loaded). An extension host's `terminal` interface takes precedence.
    /// Call before [`Core::run`].
    #[must_use]
    pub fn with_term_provider(mut self, provider: Arc<dyn crate::TermProvider>) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.term_provider = Some(provider);
        }
        self
    }

    /// Wire the clipboard sink (ADR-0021, ADR-0034 §2.6): every copy and `info.clipboard` read
    /// goes through the Reader's one queue to it. Without one, virtual copy says "clipboard not
    /// available". Call before [`Core::run`].
    #[must_use]
    pub fn with_clipboard_sink(mut self, sink: Arc<dyn crate::ClipboardSink>) -> Self {
        let Some(sh) = Arc::get_mut(&mut self.shared) else {
            tracing::error!(
                "Core::with_clipboard_sink called after the shared state was cloned: ignored"
            );
            debug_assert!(
                false,
                "Core::with_clipboard_sink must run before anything clones the shared state"
            );
            return self;
        };
        sh.clipboard = Some(sink);
        self
    }

    /// Wire the pointer output (ADR-0025 MO-4): its availability gates the keypad mouse chords, the
    /// `mouse.*` commands run on it. Call before [`Core::run`].
    #[must_use]
    pub fn with_pointer(mut self, sink: Arc<dyn gorca_output_api::PointerSink>) -> Self {
        let Some(sh) = Arc::get_mut(&mut self.shared) else {
            // A silent no-op would leave the mouse keys without a sink.
            tracing::error!("Core::with_pointer called after the shared state was cloned: ignored");
            debug_assert!(
                false,
                "Core::with_pointer must run before anything clones the shared state"
            );
            return self;
        };
        sh.pointer = Some(sink);
        self
    }

    /// Turn browse mode on: web documents are mirrored through sources made by `factory`
    /// (ADR-0003 AM-10). Call before [`Core::run`].
    #[must_use]
    pub fn with_web(mut self, factory: Arc<dyn DocSourceFactory>) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.web.factory = Some(factory);
        }
        self
    }

    /// Hand the plugin runtime to the fusion writers (document actors): plugins add facts to
    /// the fused model through the fact-source path (ADR-0026). Call before [`Core::run`].
    #[must_use]
    pub fn with_plugins(mut self, service: Arc<dyn crate::plugin_port::PluginService>) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.web.plugins = Some(service);
        }
        self
    }

    /// The directory of live web documents (tests, the debug probe).
    pub fn docs(&self) -> Arc<DocDirectory> {
        Arc::clone(&self.shared.web.docs)
    }

    /// The focus join (tests, the debug probe).
    pub fn web_join(&self) -> Arc<WebJoin> {
        Arc::clone(&self.shared.web.join)
    }

    /// Document actor counters.
    pub fn doc_counters(&self) -> Arc<DocCounters> {
        Arc::clone(&self.shared.web.counters)
    }

    /// Use `cues` as the cue sink (default: the silent placeholder). Call before [`Core::run`].
    #[must_use]
    pub fn with_cues(mut self, cues: Arc<dyn gorca_output_api::CueSink>) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.cues = cues;
        }
        self
    }

    /// Route braille presentations to `out` (ADR-0009 §6.1). Call before [`Core::run`].
    #[must_use]
    pub fn with_braille(mut self, out: Arc<dyn gorca_output_api::BrailleOut>) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.braille = Some(out);
        }
        self
    }

    /// Route utterances to `speech`. Call before [`Core::run`].
    #[must_use]
    pub fn with_speech(mut self, speech: Arc<dyn SpeechOut>) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.speech = speech;
        }
        self
    }

    /// Wire an extension host: app actors offer it their events, the Reader its presentations
    /// and commands, and its speech returns through the Reader's background lane. Call before
    /// [`Core::run`].
    #[must_use]
    pub fn with_ext(mut self, src: Arc<dyn crate::ExtSource>) -> Self {
        let Some(sh) = Arc::get_mut(&mut self.shared) else {
            // A silent no-op would load extensions that never run.
            tracing::error!("Core::with_ext called after the shared state was cloned: ignored");
            debug_assert!(
                false,
                "Core::with_ext must run before anything clones the shared state"
            );
            return self;
        };
        src.set_sink(Arc::new(crate::ext::BackgroundSink::new(
            sh.senders.background.clone(),
        )));
        sh.ext = Some(src);
        self
    }

    /// Choose the fill policy of every app announced from now on (default: R0, `NullPolicy`).
    #[must_use]
    pub fn with_fill_policy(
        mut self,
        policy: Arc<dyn Fn() -> Box<dyn FillPolicy> + Send + Sync>,
    ) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.policy = policy;
        }
        self
    }

    /// Record every node presentation in `log` (B-1 PW-10).
    #[must_use]
    pub fn with_present_log(mut self, log: Arc<PresentLog>) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.present_log = Some(log);
        }
        self
    }

    /// Register the fact sources the daemon wired (named by `debug.explain_last`). The shared
    /// runtime registers and releases its dynamic sources in the same directory.
    #[must_use]
    pub fn with_sources(mut self, sources: SourceDirectory) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.facts.set_directory(sources.clone());
            sh.sources = Arc::new(sources);
        }
        self
    }

    /// Safe mode disables every non-primary fact source (ADR-0024 TP-3). The daemon passes the
    /// startup mode; a live safe-mode change is also reflected by the supervisor.
    #[must_use]
    pub fn with_fact_safe_mode(mut self, safe_mode: bool) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.facts.set_safe_mode(safe_mode);
        }
        self
    }

    /// The process-wide fact-source runtime (plugin, extension and browser fact sources attach
    /// here; diagnostics read it).
    pub fn fact_engine(&self) -> FactEngine {
        self.shared.facts.clone()
    }

    /// The process-wide epoch cell (written by the input lane and the Reader).
    pub fn epoch(&self) -> Arc<EpochCell> {
        Arc::clone(&self.shared.epoch)
    }

    /// The focused application, published by the Reader for the connector's eviction policy.
    pub fn focused_app(&self) -> Arc<FocusedApp> {
        Arc::clone(&self.shared.focused)
    }

    pub fn mirrors(&self) -> Arc<MirrorDirectory> {
        Arc::clone(&self.shared.mirrors)
    }

    pub fn stats(&self) -> Arc<CoreStats> {
        Arc::clone(&self.shared.stats)
    }

    /// The shared ingress budget; every application announced to this core charges it.
    pub fn slot_budget(&self) -> Arc<SlotBudget> {
        Arc::clone(&self.budget)
    }

    /// The cells the input lane reads and the Reader acknowledges through.
    pub fn lane_links(&self) -> Arc<LaneLinks> {
        Arc::clone(&self.shared.links)
    }

    /// The effective settings (file plus runtime changes); the Reader is the only writer.
    pub fn settings_cell(&self) -> Arc<ArcSwap<Settings>> {
        Arc::clone(&self.shared.settings)
    }

    /// The published profile snapshot; the Reader is the only writer.
    pub fn profile_cell(&self) -> Arc<gorca_config::profiles::ProfileCell> {
        Arc::clone(&self.shared.profiles)
    }

    /// The privacy gate shared with the speech viewer (ADR-0011 §2.6).
    pub fn viewer_gate(&self) -> Arc<crate::viewer::ViewerGate> {
        Arc::clone(&self.shared.viewer_gate)
    }

    /// The grab set the keyboard source should apply, with its lookup context. Latest wins.
    pub fn grab_requests(&self) -> watch::Receiver<GrabSet> {
        self.shared.grabs.subscribe()
    }

    /// Write access to the grab set, for the input lane's own safety nets (LM-3): when the
    /// Reader is stalled, the lane must be able to hand the keyboard back by itself.
    pub fn grab_sender(&self) -> Arc<watch::Sender<GrabSet>> {
        Arc::clone(&self.shared.grabs)
    }

    /// Requests for the config task (`settings.reload`, `settings.save`). Taken once.
    pub fn take_config_requests(&mut self) -> Option<mpsc::Receiver<ConfigRequest>> {
        self.config_rx.take()
    }

    /// Requests for the daemon's supervisor (`session.save_diagnostics`,
    /// `session.safe_mode_off`). Taken once.
    pub fn take_daemon_requests(&mut self) -> Option<mpsc::Receiver<DaemonRequest>> {
        self.daemon_rx.take()
    }

    /// Supervisor notices to speak once after the startup settings load. Call before
    /// [`Core::run`].
    #[must_use]
    pub fn with_startup_notices(mut self, notices: Vec<StartupNotice>) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.startup_notices = notices;
        }
        self
    }

    /// The daemon's onboarding startup decision (ADR-0012 §2.9). Call before [`Core::run`].
    #[must_use]
    pub fn with_onboarding_boot(mut self, boot: crate::onboarding::OnboardingBoot) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.onboarding_boot = boot;
        }
        self
    }

    /// Install the in-memory presentation ring sink for diagnostics. Call before [`Core::run`].
    #[must_use]
    pub fn with_presentation_sink(
        mut self,
        sink: Arc<dyn crate::present::PresentationSink>,
    ) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.presentation = Some(sink);
        }
        self
    }

    /// Install the reader lane's liveness probe (M11). Call before [`Core::run`].
    #[must_use]
    pub fn with_reader_probe(mut self, probe: gorca_rt::ProbeLane) -> Self {
        if let Some(sh) = Arc::get_mut(&mut self.shared) {
            sh.reader_probe = Some(probe);
        }
        self
    }

    /// Producer side of the Reader's inbox, for the input lane.
    pub fn reader_senders(&self) -> ReaderSenders {
        self.shared.senders.clone()
    }

    /// Create the registrar a connector announces its applications through. The core serves it
    /// while [`Core::run`] runs.
    pub fn connector_registrar(&mut self, connector: ConnectorId) -> AppRegistrar {
        let (registrar, rx) = registrar_channel(connector, REGISTRAR_QUEUE);
        self.registrars.push((connector, rx));
        registrar
    }

    /// Runs until `shutdown` is cancelled, then stops every task it owns.
    pub async fn run(self, shutdown: CancellationToken) -> Result<(), CoreError> {
        let Core {
            cfg,
            shared,
            inbox,
            registrars,
            budget,
            config_rx: _,
            daemon_rx: _,
            hub_rx,
            repr_rx,
            experience_rx,
            map_rx,
        } = self;
        let mut tasks = TaskSet::new(shutdown.child_token());
        shared
            .experience
            .set_background_sender(Some(shared.senders.background.clone()));
        let (fetch_tx, fetch_rx) = mpsc::channel::<FetchJob>(FETCH_QUEUE);

        tasks.spawn(
            "fetch-dispatcher",
            fetch_dispatcher(Arc::clone(&shared), fetch_rx),
        );
        tasks.spawn(
            "fact-runtime",
            fact_runtime_tick(shared.facts.clone(), tasks.token()),
        );
        if shared.representation.is_enabled()
            && let Some(rx) = repr_rx
        {
            tasks.spawn(
                "representation-worker",
                crate::representation::run_worker_supervised(
                    rx,
                    shared.senders.background.clone(),
                    tasks.token(),
                    shared.representation.clone(),
                ),
            );
        }
        if shared.experience.is_enabled()
            && let Some(rx) = experience_rx
        {
            tasks.spawn(
                "experience-worker",
                crate::experience::run_worker_supervised(
                    shared.experience.clone(),
                    rx,
                    tasks.token(),
                ),
            );
        }
        if shared.map.is_enabled()
            && let Some(rx) = map_rx
        {
            tasks.spawn(
                "map-worker",
                crate::map::run_worker_supervised(shared.map.clone(), rx, tasks.token()),
            );
        }
        if let (Some(factory), Some(rx)) = (shared.web.factory.clone(), hub_rx) {
            let cfg = HubCfg {
                factory,
                build_hold: crate::doc_registry::BUILD_HOLD,
                retry_unit: Duration::from_secs(1),
                join: Arc::clone(&shared.web.join),
                docs: Arc::clone(&shared.web.docs),
                notices: shared.senders.docs.clone(),
                counters: Arc::clone(&shared.web.counters),
                profiles: Arc::clone(&shared.profiles),
                settings: Arc::clone(&shared.settings),
                plugins: shared.web.plugins.clone(),
                facts: shared.facts.clone(),
            };
            tasks.spawn("doc-registry", run_hub(cfg, rx, tasks.token()));
        }
        // One registry for all connectors: C-5 and C-5b hold across them.
        let table = Arc::new(Mutex::new(ScopeRegistry::new(
            budget,
            cfg.source_preference,
        )));
        let app_tokens: Arc<Mutex<HashMap<AppId, AppToken>>> = Arc::default();
        for (connector, rx) in registrars {
            tasks.spawn(
                "registrar",
                registrar_service(
                    connector,
                    rx,
                    Arc::clone(&table),
                    Arc::clone(&shared),
                    Arc::clone(&app_tokens),
                    shutdown.child_token(),
                ),
            );
        }

        let lane_token = shutdown.child_token();
        let lane_dead = CancellationToken::new();
        let lane = {
            let (shared, token, dead) =
                (Arc::clone(&shared), lane_token.clone(), lane_dead.clone());
            let max_restarts = cfg.max_reader_restarts;
            spawn_lane(Lane::Reader, move || {
                reader_lane(&shared, inbox, &fetch_tx, &token, &dead, max_restarts);
            })
            .map_err(|e| CoreError::Lane(e.to_string()))?
        };

        tracing::debug!("core running");
        let lane_died = tokio::select! {
            () = shutdown.cancelled() => false,
            () = lane_dead.cancelled() => {
                tracing::error!("the reader lane is dead; stopping so that it is restarted");
                shutdown.cancel();
                true
            }
        };
        tracing::debug!("core shutting down");
        lane_token.cancel();
        let reports = tasks.shutdown(cfg.shutdown_grace).await;
        shared.facts.shutdown();
        // The lane wakes on its token; joining it must not block a worker for long.
        let joined = tokio::task::spawn_blocking(move || lane.join());
        let lane_exit = tokio::time::timeout(cfg.shutdown_grace, joined).await;
        if let Ok(Ok(exit)) = lane_exit
            && exit != gorca_rt::LaneExit::Clean
        {
            return Err(CoreError::TaskPanicked("reader"));
        }
        if lane_died {
            return Err(CoreError::ReaderLaneDied);
        }
        match reports.iter().find(|r| r.exit == TaskExit::Panicked) {
            Some(r) => Err(CoreError::TaskPanicked(r.name)),
            None => Ok(()),
        }
    }
}

/// Serves `Announce`/`Retire` for one connector and owns the app actors it creates. Preemption
/// retires the old owner (token, mirror, app handle, Reader `AppGone`) before spawning the new
/// actor; the shared token map lets any registrar cancel an app owned by another connector.
async fn registrar_service(
    connector: ConnectorId,
    mut rx: mpsc::Receiver<RegistrarRequest>,
    table: Arc<Mutex<ScopeRegistry>>,
    shared: Arc<Shared>,
    tokens: Arc<Mutex<HashMap<AppId, AppToken>>>,
    token: CancellationToken,
) {
    let mut actors = TaskSet::new(token.child_token());
    loop {
        tokio::select! {
            biased;
            () = token.cancelled() => break,
            req = rx.recv() => {
                let Some(req) = req else { break };
                match req {
                    RegistrarRequest::Announce {
                        scope,
                        info,
                        identity,
                        reply,
                    } => {
                        let outcome = table
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .register(connector, scope, &info, &identity, IngressConfig::default());
                        match outcome {
                            Ok(registered) => {
                                let gorca_connector_api::Registered { channel, preempted } =
                                    registered;
                                for old in preempted {
                                    bump(&shared.stats.sources_preempted);
                                    // S-1: retire the old actor's latch and cancellation and
                                    // wait (bounded) for its task to finish before touching its
                                    // shared state or telling the Reader it is gone. Its own
                                    // cleanup may remove the old app first; doing it again after
                                    // exit clears anything a racing pump wrote meanwhile.
                                    let old_token = tokens
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner)
                                        .remove(&old);
                                    if let Some(t) = old_token {
                                        t.retired.store(true, Ordering::Release);
                                        t.cancel.cancel();
                                        let exited =
                                            tokio::time::timeout(ACTOR_EXIT_TIMEOUT, t.exited)
                                                .await;
                                        if exited.is_err() {
                                            tracing::warn!(
                                                ?old,
                                                "preempted app actor did not exit in time"
                                            );
                                        }
                                    }
                                    shared.mirrors.remove(old);
                                    shared.apps.remove(old);
                                    let _ = shared
                                        .senders
                                        .focus
                                        .try_send(FocusLaneMsg::AppGone(old));
                                }
                                let app = channel.port.app;
                                let app_token = token.child_token();
                                let retired = Arc::new(AtomicBool::new(false));
                                let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
                                tokens
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .insert(
                                        app,
                                        AppToken {
                                            cancel: app_token.clone(),
                                            retired: Arc::clone(&retired),
                                            exited: exit_rx,
                                        },
                                    );
                                spawn_app_actor(
                                    &mut actors,
                                    &shared,
                                    channel.ingress,
                                    channel.control,
                                    channel.requests,
                                    app,
                                    &info,
                                    app_token,
                                    retired,
                                    exit_tx,
                                );
                                bump(&shared.stats.apps_announced);
                                bump(&shared.stats.sources_announced);
                                match info.connector_kind {
                                    ConnectorKind::Atspi => {
                                        bump(&shared.stats.sources_announced_atspi);
                                    }
                                    ConnectorKind::AccessKit => {
                                        bump(&shared.stats.sources_announced_accesskit);
                                    }
                                    ConnectorKind::Fake | ConnectorKind::Newton => {}
                                }
                                let _ = reply.send(Ok(channel.port));
                            }
                            Err(e) => {
                                record_announce_error(&shared.stats, &info, &e);
                                let _ = reply.send(Err(e));
                            }
                        }
                    }
                    RegistrarRequest::Retire { app } => {
                        table.lock().unwrap_or_else(PoisonError::into_inner).retire(app);
                        let old_token = tokens
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .remove(&app);
                        if let Some(t) = old_token {
                            t.retired.store(true, Ordering::Release);
                            t.cancel.cancel();
                            let exited =
                                tokio::time::timeout(ACTOR_EXIT_TIMEOUT, t.exited).await;
                            if exited.is_err() {
                                tracing::warn!(?app, "retired app actor did not exit in time");
                            }
                        }
                        shared.mirrors.remove(app);
                        shared.apps.remove(app);
                    }
                }
            }
            Some(_) = actors.join_next() => {}
        }
    }
    actors.shutdown(Duration::from_millis(500)).await;
}

/// Account a failed announcement (counters and redacted debug logs; no app text).
fn record_announce_error(shared: &CoreStats, info: &gorca_model::AppInfo, e: &RegistrarError) {
    match e {
        RegistrarError::Deduplicated { preferred } => {
            bump(&shared.sources_deduped);
            bump(&shared.sources_retries);
            match info.connector_kind {
                ConnectorKind::Atspi => bump(&shared.sources_deduped_atspi),
                ConnectorKind::AccessKit => bump(&shared.sources_deduped_accesskit),
                ConnectorKind::Fake | ConnectorKind::Newton => {}
            }
            tracing::debug!(
                connector = ?info.connector_kind,
                preferred = ?preferred,
                label_bytes = info.app_name.len(),
                "source announcement deduplicated"
            );
        }
        RegistrarError::Refused { reason } => {
            match reason {
                RefusalReason::UnverifiedNonPreferred => {
                    bump(&shared.sources_unverified_refused);
                }
                RefusalReason::WebAppWithoutPrivateDetection => {
                    bump(&shared.sources_web_refused);
                }
            }
            tracing::debug!(
                connector = ?info.connector_kind,
                %reason,
                label_bytes = info.app_name.len(),
                "source announcement refused"
            );
        }
        RegistrarError::Timeout | RegistrarError::Full => {
            bump(&shared.sources_retries);
        }
        RegistrarError::Duplicate | RegistrarError::Closed => {}
    }
}

#[allow(clippy::too_many_arguments)] // the channel ends plus the announced identity; a struct would only rename them
fn spawn_app_actor(
    actors: &mut TaskSet,
    shared: &Arc<Shared>,
    ingress: gorca_ingress::IngressReceiver,
    control: mpsc::Receiver<gorca_connector_api::AppControl>,
    requests: mpsc::Sender<BackendRequest>,
    app: AppId,
    info: &gorca_model::AppInfo,
    token: CancellationToken,
    retired: Arc<AtomicBool>,
    exit: tokio::sync::oneshot::Sender<()>,
) {
    let (writer, handle) = mirror_for(app, Some(Arc::clone(&shared.mirror_budget)));
    shared.mirrors.insert(app, &handle);
    shared.mirrors.set_connector_kind(app, info.connector_kind);
    let (health_tx, health_rx) = mpsc::channel(HEALTH_QUEUE);
    let (fill_tx, fill_rx) = mpsc::channel(FILL_QUEUE);
    let admits = Arc::new(AtomicBool::new(true));
    let settings = shared.settings.load();
    let sensitive_now = app_is_sensitive(&settings, info);
    if sensitive_now {
        shared.mirrors.mark_app_sensitive(app);
    }
    shared.mirrors.set_verified_shell(app, info.verified_shell);
    let sensitive = Arc::new(AtomicBool::new(sensitive_now));
    writer.set_graph_meta(gorca_graph::GraphMeta::from_app_info(info, sensitive_now));
    let info_cell = Arc::new(ArcSwap::from_pointee(info.clone()));
    let identity_resolved = Arc::new(AtomicBool::new(false));
    shared.apps.insert(
        app,
        &AppHandle {
            requests: requests.clone(),
            health: health_tx.clone(),
            admits: Arc::clone(&admits),
            fill: fill_tx,
            sensitive: Arc::clone(&sensitive),
            info: Arc::clone(&info_cell),
            identity_resolved: Arc::clone(&identity_resolved),
            private_windows: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
        },
    );
    let links = ReaderLinks {
        focus: shared.senders.focus.clone(),
        background: shared.senders.background.clone(),
    };
    let fact_runtime = FactRuntime::new(shared.facts.clone(), app_scope(app));
    let fact_wake = Arc::new(tokio::sync::Notify::new());
    let wake_cb = {
        let wake = Arc::clone(&fact_wake);
        Arc::new(move || wake.notify_one()) as Arc<dyn Fn() + Send + Sync>
    };
    let fact_guard = shared
        .facts
        .register_wake(gorca_fact_api::WriterKey::of(fact_runtime.scope), wake_cb);
    let actor = AppActor::new(app, writer, ingress, control, links)
        .with_fact_runtime(fact_runtime)
        .with_policy(
            (shared.policy)(),
            shared.limits.clone(),
            Some(Arc::clone(&shared.global_rate)),
        )
        .with_fill_channel(fill_rx)
        .with_focused(Arc::clone(&shared.focused))
        .with_settings(Arc::clone(&shared.settings))
        .with_sensitive_latch(sensitive)
        .with_app_identity(info_cell, identity_resolved, info)
        .with_directory(Arc::clone(&shared.mirrors))
        .with_text(TextLink {
            tx: shared.senders.text.clone(),
            dropped: Arc::clone(&shared.text_dropped),
        })
        .with_retired(retired)
        .with_representation(shared.representation.clone());
    let actor = match &shared.web.plugins {
        Some(svc) => actor.with_plugins(Arc::clone(svc)),
        None => actor,
    };
    let actor = match &shared.ext {
        Some(src) => actor.with_ext(Arc::clone(src)),
        None => actor,
    };
    let actor = if shared.web.factory.is_some() {
        actor.with_web(WebLink {
            hub: shared.web.hub.clone(),
            join: Arc::clone(&shared.web.join),
            docs: Arc::clone(&shared.web.docs),
        })
    } else {
        actor
    };
    let shared = Arc::clone(shared);
    actors.spawn("app-actor", async move {
        // Dropping this sender on return/drop wakes a preemption/retire waiter (S-1).
        let _exit = exit;
        run_app_actor(
            actor, health_rx, health_tx, requests, admits, shared, token, fact_wake, fact_guard,
        )
        .await;
    });
}

/// The async shell around [`AppActor::pump`]: waits for work, pumps, sends the requests the fill
/// driver issued under their deadlines (each in a task owned by `fills`, cancelled with the
/// actor) and feeds their replies back.
#[allow(clippy::too_many_arguments)]
async fn run_app_actor(
    mut actor: AppActor,
    mut health_rx: mpsc::Receiver<HealthMsg>,
    health_tx: mpsc::Sender<HealthMsg>,
    requests: mpsc::Sender<BackendRequest>,
    admits: Arc<AtomicBool>,
    shared: Arc<Shared>,
    token: CancellationToken,
    fact_wake: Arc<tokio::sync::Notify>,
    _fact_guard: WakeGuard,
) {
    let app = actor.app();
    let mut ticker = tokio::time::interval(HEALTH_TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut probes: JoinSet<()> = JoinSet::new();
    let mut fills: JoinSet<FillDone> = JoinSet::new();
    loop {
        let mut effects = Vec::new();
        let wake = actor.next_wake();
        tokio::select! {
            biased;
            () = token.cancelled() => break,
            () = actor.ready() => {}
            () = fact_wake.notified() => {}
            Some(msg) = health_rx.recv() => {
                effects.extend(actor.on_health(msg, Instant::now()));
            }
            _ = ticker.tick() => {
                effects.extend(actor.on_health(HealthMsg::Tick, Instant::now()));
            }
            Some(_) = probes.join_next() => {}
            Some(done) = fills.join_next() => {
                if let Ok(d) = done {
                    effects.extend(actor.on_fill_reply(d.id, d.issued_at, d.result, Instant::now()));
                }
            }
            () = sleep_until(wake), if wake.is_some() => {
                actor.poll_timers(Instant::now());
            }
        }
        let route = actor.pump(Instant::now());
        if route.coalesced > 0 {
            shared
                .stats
                .coalesced
                .fetch_add(route.coalesced, Ordering::Relaxed);
        }
        admits.store(actor.health().admits_requests(), Ordering::Release);
        let mut issued = route.issued;
        issued.extend(actor.take_issued());
        for f in issued {
            if fills.len() >= FILL_TASKS_MAX {
                // The driver bounds this far below the cap; a refused task is a lost reply.
                tracing::warn!(?app, "fill task cap reached; dropping a request");
                continue;
            }
            let requests = requests.clone();
            let id = ReqId(shared.next_req.fetch_add(1, Ordering::Relaxed));
            fills.spawn(async move {
                let op = backend_op(&f.op);
                let result = request(&requests, id, f.class, op, Deadline(f.deadline)).await;
                FillDone {
                    id: f.id,
                    issued_at: f.issued_at,
                    result,
                }
            });
        }
        for e in effects {
            if matches!(e, HealthEffect::SendProbe) && probes.is_empty() {
                let (requests, health, clock) =
                    (requests.clone(), health_tx.clone(), shared.clock.clone());
                let id = ReqId(shared.next_req.fetch_add(1, Ordering::Relaxed));
                probes.spawn(async move {
                    // I-4: one cheap probe with an Interactive deadline.
                    let deadline = Deadline::for_class(&clock, BudgetClass::Interactive);
                    let r = request(
                        &requests,
                        id,
                        BudgetClass::Interactive,
                        BackendOp::Probe,
                        deadline,
                    )
                    .await;
                    let msg = if r.is_ok() {
                        HealthMsg::ProbeOk
                    } else {
                        HealthMsg::ProbeTimeout
                    };
                    let _ = health.try_send(msg);
                });
            }
        }
        if route.gone || matches!(actor.health(), AppHealth::Gone) {
            break;
        }
    }
    probes.abort_all();
    fills.abort_all();
    actor.close_fact_scope();
    shared.mirrors.remove(app);
    shared.apps.remove(app);
}

/// The core's small fact-runtime driver: wakes writers with pending port facts (direct
/// `FactPort::offer` has no callback in the pure fact-api contract) and advances the runtime
/// time wheel (quiet windows, parked expiry, TTL, detach grace and maintenance).
async fn fact_runtime_tick(engine: FactEngine, token: CancellationToken) {
    let mut tick = tokio::time::interval(Duration::from_millis(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut n = 0u32;
    loop {
        tokio::select! {
            () = token.cancelled() => break,
            _ = tick.tick() => {}
        }
        engine.wake_pending();
        n = n.wrapping_add(1);
        if n.is_multiple_of(50) {
            let _ = engine.tick();
        }
    }
}

/// Most fill requests an app actor awaits at once (the driver admits at most 8).
const FILL_TASKS_MAX: usize = 64;

struct FillDone {
    id: gorca_mirror::fill::FillReqId,
    issued_at: u64,
    result: Result<BackendReply, BackendError>,
}

fn backend_op(op: &FillOp) -> BackendOp {
    match op {
        FillOp::Fetch { node, want } => BackendOp::Fetch {
            node: *node,
            want: *want,
        },
        FillOp::ChildSnapshots { node, range, want } => BackendOp::ChildSnapshots {
            node: *node,
            range: range.clone(),
            want: *want,
        },
        FillOp::Siblings {
            parent,
            node,
            before,
            after,
            indexed,
            want,
        } => BackendOp::Siblings {
            parent: *parent,
            node: *node,
            before: *before,
            after: *after,
            indexed: *indexed,
            want: *want,
        },
        FillOp::Ancestry {
            node,
            max_depth,
            want,
        } => BackendOp::Ancestry {
            node: *node,
            max_depth: *max_depth,
            want: *want,
        },
        FillOp::Subtree { root, max_nodes } => BackendOp::Subtree {
            root: *root,
            max_nodes: *max_nodes,
        },
        FillOp::CacheDump { max_nodes } => BackendOp::CacheDump {
            max_nodes: *max_nodes,
        },
    }
}

async fn fetch_dispatcher(shared: Arc<Shared>, mut rx: mpsc::Receiver<FetchJob>) {
    let mut set: JoinSet<()> = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            Some(_) = set.join_next() => {}
            job = rx.recv() => {
                let Some(job) = job else { break };
                if set.len() >= MAX_FETCHES_IN_FLIGHT {
                    bump(&shared.stats.fetch_refused);
                    reply(&shared, job, Err(BackendError::Busy));
                } else {
                    set.spawn(do_fetch(Arc::clone(&shared), job));
                }
            }
        }
    }
    set.abort_all();
}

fn reply(
    shared: &Shared,
    job: FetchJob,
    result: Result<Arc<gorca_model::NodeSnapshot>, BackendError>,
) {
    // E-3: an answer to a superseded question is dropped here, never spoken.
    if job.epoch < shared.epoch.current() {
        bump(&shared.stats.stale_dropped);
        return;
    }
    let q = QueryReply {
        node: job.node,
        epoch: job.epoch,
        kind: job.kind,
        result,
    };
    if shared.senders.replies.try_send(q).is_err() {
        tracing::warn!(node = ?job.node, "reader reply queue full; dropping an answer");
    }
}

async fn do_fetch(shared: Arc<Shared>, job: FetchJob) {
    let Some(handle) = shared.apps.get(job.node.app) else {
        reply(&shared, job, Err(BackendError::Gone));
        return;
    };
    if !handle.admits.load(Ordering::Acquire) {
        // I-4: a Hung app gets no request but its probe; the Reader falls back to the mirror.
        bump(&shared.stats.fetch_refused);
        reply(&shared, job, Err(BackendError::Busy));
        return;
    }
    let deadline = Deadline::for_class(&shared.clock, job.class);
    let id = ReqId(shared.next_req.fetch_add(1, Ordering::Relaxed));
    let op = BackendOp::Fetch {
        node: job.node,
        want: job.mask,
    };
    let result = request(&handle.requests, id, job.class, op, deadline).await;
    if let Err(e) = &result {
        tracing::debug!(node = ?job.node, error = %e, "fetch failed");
    }
    let health = match &result {
        Ok(_) => {
            bump(&shared.stats.fetch_ok);
            Some(HealthMsg::Success)
        }
        Err(BackendError::Timeout) => {
            bump(&shared.stats.fetch_timeout);
            Some(HealthMsg::Timeout { class: job.class })
        }
        Err(BackendError::Busy) => {
            bump(&shared.stats.fetch_refused);
            None
        }
        Err(
            BackendError::Gone
            | BackendError::NotSupported
            | BackendError::Protocol(_)
            | BackendError::Unresolved,
        ) => {
            bump(&shared.stats.fetch_failed);
            None
        }
    };
    if let Some(h) = health {
        let _ = handle.health.try_send(h);
    }
    let result = result.and_then(|r| match r {
        BackendReply::Node(n) => Ok(n),
        BackendReply::Children(_)
        | BackendReply::Subtree(_)
        | BackendReply::Text(_)
        | BackendReply::CaretOffset(_)
        | BackendReply::TextAttributes(_)
        | BackendReply::ActionDone
        | BackendReply::Hit(_)
        | BackendReply::Matches(_)
        | BackendReply::Lines(_)
        | BackendReply::Unit(_)
        | BackendReply::Selections(_)
        | BackendReply::Format(_)
        | BackendReply::Target(_)
        | BackendReply::Window(_) => {
            Err(BackendError::Protocol("unexpected reply kind".to_owned()))
        }
    });
    // X-5 fail-closed: the Reader's direct reply must carry the secret mark as well, and it is
    // sent here before the app actor's fill loop can mark its own copy. The current identity
    // (updated on `Appeared`) is matched against the current settings on every fetch, so a live
    // denylist reload applies to a running app; once true the latch stays set for its lifetime.
    // An unresolved placeholder identity is marked secret provisionally (never latched).
    //
    // R4-5: load `identity_resolved` (Acquire) before `info`. The app actor stores `info` first
    // and then sets `identity_resolved` with Release, so observing `resolved == true` guarantees
    // the resolved identity is the one loaded below; a placeholder snapshot can never be paired
    // with a resolved flag and skip the provisional mark.
    let mut sticky_x5 = handle.sensitive.load(Ordering::Acquire);
    let (info, resolved) = load_fetch_identity(&handle.info, &handle.identity_resolved);
    let mut provisional_x5 = false;
    if !sticky_x5 {
        let settings = shared.settings.load();
        if app_is_sensitive(&settings, &info) {
            handle.sensitive.store(true, Ordering::Release);
            note_x5_sensitive(&shared, job.node.app);
            sticky_x5 = true;
        } else if !resolved && info_is_placeholder(&info) {
            provisional_x5 = true;
        }
    }
    // X-6 fail-closed: a node inside a modal prompt subtree may not be in the mirror cache yet
    // (a cold focus fetch), but its ancestor is marked SECRET there; walk the reply's mirror
    // ancestry so every direct fetch route (focus, revalidate, state, name, info) carries the
    // mark into presentation, the speech history and the presentation log.
    let shell_prompt = info.verified_shell;
    let private_roots: Vec<NodeKey> = handle
        .private_windows
        .lock()
        .map(|g| g.iter().copied().collect())
        .unwrap_or_default();
    let intrinsic_secret = result.as_ref().is_ok_and(|n| {
        snapshot_sticky_secret(n)
            || x6_ancestor_is_secret_with_roots(&shared.mirrors, n, shell_prompt, &private_roots)
            || private_window_or_doc_secret(&shared, job.node, n, &private_roots)
    });
    let result = result.map(|n| {
        if sticky_x5 || intrinsic_secret {
            if n.forced_secret() {
                n
            } else {
                Arc::new((*n).clone().force_secret())
            }
        } else if provisional_x5 {
            if n.provisional_secret() {
                n
            } else {
                Arc::new((*n).clone().force_provisional_secret())
            }
        } else {
            n
        }
    });
    // The app actor owns the mirror: it applies the reply (late-reply rules, tombstone on Gone).
    // The Reader gets the answer first; this is off the latency path.
    let _ = handle.fill.try_send(FillMsg::ReaderFetch {
        node: job.node,
        issued_at: job.issued_at,
        result: result.clone(),
    });
    reply(&shared, job, result);
}

/// X-6 prompt-root classification of a snapshot from its normalised semantics.
fn snapshot_sem(
    s: &NodeSnapshot,
) -> Option<(gorca_model::sem::SemRole, gorca_model::sem::SemFlags)> {
    if let Some(e) = s.sem().entry.as_deref() {
        return Some((e.sem.role, e.sem.flags));
    }
    s.sem().rec.as_ref().map(|r| (r.sem.role, r.sem.flags))
}

fn snapshot_is_dialog(s: &NodeSnapshot) -> bool {
    snapshot_sem(s).is_some_and(|(role, _)| {
        matches!(
            role,
            gorca_model::sem::SemRole::Dialog | gorca_model::sem::SemRole::AlertDialog
        )
    })
}

fn snapshot_is_modal_dialog(s: &NodeSnapshot) -> bool {
    snapshot_sem(s).is_some_and(|(role, flags)| {
        matches!(
            role,
            gorca_model::sem::SemRole::Dialog | gorca_model::sem::SemRole::AlertDialog
        ) && flags.contains(gorca_model::sem::SemFlags::MODAL)
    })
}

fn snapshot_is_window(s: &NodeSnapshot) -> bool {
    snapshot_sem(s).is_some_and(|(role, _)| role == gorca_model::sem::SemRole::Window)
}

/// Sticky secret signals of a snapshot: everything `is_sensitive` reports except the
/// releasable provisional X-5 flag (R4-2). X-6 structural checks and direct-fetch sticky marks
/// use this so a placeholder application's provisional window never turns into a permanent
/// secret mark on an ordinary application.
fn snapshot_sticky_secret(s: &NodeSnapshot) -> bool {
    s.forced_secret()
        || s.sem()
            .entry
            .as_deref()
            .is_some_and(gorca_model::redact::entry_is_secret)
        || s.sem().rec.as_ref().is_some_and(|r| {
            gorca_present::is_secret_role(r.sem.role)
                || r.sem.flags.contains(gorca_model::sem::SemFlags::SECRET)
        })
}

fn snapshot_is_password(s: &NodeSnapshot) -> bool {
    // The shared secret question without the provisional X-5 flag (native password or the
    // fused/normalised SECRET mark).
    snapshot_sticky_secret(s)
}

/// An application-wide X-5/X-6 secret mark on a snapshot: the fused or source `SECRET` flag, or
/// the core's own sticky forced mark that is not merely a native password role. A plain password
/// field elsewhere in an ordinary application is not a prompt proof (R5-5); the structural
/// prompt-root check still examines password nodes inside candidate prompt roots.
fn snapshot_app_secret_mark(s: &NodeSnapshot) -> bool {
    if s.sem()
        .entry
        .as_deref()
        .is_some_and(|e| e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET))
        || s.sem()
            .rec
            .as_ref()
            .is_some_and(|r| r.sem.flags.contains(gorca_model::sem::SemFlags::SECRET))
    {
        return true;
    }
    s.forced_secret() && !s.native_password()
}

/// Load the fetch dispatcher's view of an application identity (R4-5): `identity_resolved` is
/// read with Acquire **before** the identity cell. The app actor's `Appeared` stores the new
/// identity first and then sets `identity_resolved` with Release, so observing `resolved ==
/// true` guarantees the identity loaded here is the resolved one; the placeholder snapshot can
/// never pair with a resolved flag and skip the provisional X-5 mark.
fn load_fetch_identity(
    info: &arc_swap::ArcSwap<gorca_model::AppInfo>,
    identity_resolved: &AtomicBool,
) -> (Arc<gorca_model::AppInfo>, bool) {
    let resolved = identity_resolved.load(Ordering::Acquire);
    let loaded = info.load_full();
    (loaded, resolved)
}

/// Does the mirror subtree rooted at `root` contain a password node? Bounded in depth and node
/// count (the per-fetch cumulative budget in [`X6Scan`]) so a huge or hostile tree never stalls
/// the fetch dispatcher.
const MAX_X6_SCAN_NODES: usize = 2048;
/// Live nodes visited by the incomplete-ancestry fallback and candidate prompt roots examined
/// (bounded alongside the per-fetch node budget, so half the budget stays for subtree probes).
const MAX_X6_GAP_SCAN: usize = 1024;
const MAX_X6_GAP_CANDIDATES: usize = 128;

/// One direct fetch's bounded structural X-6 scan: a cumulative node budget shared by every
/// ancestor probe, the subtree password checks and the incomplete-ancestry fallback, plus memo
/// tables so an ancestor chain does not rescan the same subtree/window walk (R4-8).
struct X6Scan {
    budget: usize,
    exhausted: bool,
    subtree: HashMap<NodeKey, bool>,
    shells: HashMap<NodeKey, bool>,
    /// X-10 private window frames: secret marks inside these subtrees belong to the window
    /// only and are not an application-wide X-5/X-6 proof in the incomplete-ancestry fallback.
    private_roots: Vec<NodeKey>,
}

impl X6Scan {
    fn new() -> Self {
        Self {
            budget: MAX_X6_SCAN_NODES,
            exhausted: false,
            subtree: HashMap::new(),
            shells: HashMap::new(),
            private_roots: Vec::new(),
        }
    }

    /// Spend one node of the per-fetch budget. False once the budget is gone (the result is then
    /// unprovable and the structural checks fail closed); `exhausted` stays set for the fetch.
    fn take(&mut self) -> bool {
        if self.budget == 0 {
            self.exhausted = true;
            return false;
        }
        self.budget -= 1;
        true
    }
}

fn mirror_subtree_has_password_in(dir: &MirrorDirectory, root: NodeKey, scan: &mut X6Scan) -> bool {
    if let Some(&hit) = scan.subtree.get(&root) {
        return hit;
    }
    let max_depth = usize::try_from(gorca_doc_source_api::limits::MAX_DEPTH).unwrap_or(usize::MAX);
    let mut stack = vec![(root, 0usize)];
    let mut found = false;
    let mut ran_out = false;
    while let Some((key, depth)) = stack.pop() {
        if depth > max_depth {
            continue;
        }
        if !scan.take() {
            ran_out = true;
            break;
        }
        let Lookup::Hit(s) = dir.lookup(key) else {
            continue;
        };
        if snapshot_is_password(&s) {
            found = true;
            break;
        }
        if let gorca_model::ChildList::Known(children) = s.children() {
            for c in children.iter().rev() {
                if c.app == key.app {
                    stack.push((*c, depth + 1));
                }
            }
        }
    }
    // An unprovable subtree is treated as containing a password (fail closed, bounded).
    let hit = found || ran_out;
    scan.subtree.insert(root, hit);
    hit
}

/// Does the mirror ancestry of `key` include another Window? The Shell lock prompt is a nested
/// window over its main stage; the outermost window is never a prompt root.
fn mirror_has_window_ancestor_in(dir: &MirrorDirectory, key: NodeKey, scan: &mut X6Scan) -> bool {
    if let Some(&hit) = scan.shells.get(&key) {
        return hit;
    }
    let max_hops = usize::try_from(gorca_doc_source_api::limits::MAX_DEPTH).unwrap_or(usize::MAX);
    let mut cur = dir.lookup(key).hit().and_then(|s| s.parent());
    let mut found = false;
    for _ in 0..max_hops {
        let Some(k) = cur else { break };
        if k.app != key.app {
            break;
        }
        if !scan.take() {
            found = true;
            break;
        }
        let Lookup::Hit(s) = dir.lookup(k) else {
            break;
        };
        if snapshot_is_window(&s) {
            found = true;
            break;
        }
        cur = s.parent();
    }
    scan.shells.insert(key, found);
    found
}

/// Is `key` an X-6 prompt root by structure (not yet marked in the mirror)? A modal Dialog/
/// AlertDialog in any app, or any Dialog/AlertDialog or nested Window in the verified Shell
/// (the real GNOME Shell polkit/lock shapes carry no `modal` state), that contains a password.
fn mirror_is_prompt_root_in(
    dir: &MirrorDirectory,
    key: NodeKey,
    shell_prompt: bool,
    scan: &mut X6Scan,
) -> bool {
    let Lookup::Hit(s) = dir.lookup(key) else {
        return false;
    };
    let is_root = snapshot_is_modal_dialog(&s)
        || (shell_prompt
            && (snapshot_is_dialog(&s)
                || (snapshot_is_window(&s) && mirror_has_window_ancestor_in(dir, key, scan))));
    is_root && mirror_subtree_has_password_in(dir, key, scan)
}

#[cfg(test)]
fn mirror_is_prompt_root(dir: &MirrorDirectory, key: NodeKey, shell_prompt: bool) -> bool {
    mirror_is_prompt_root_in(dir, key, shell_prompt, &mut X6Scan::new())
}

/// Bounded fallback for an incomplete mirror ancestry (R4-1): does the application's live
/// mirror contain an X-6 prompt root or an application-wide X-5/X-6 secret mark? Visits at most
/// [`MAX_X6_GAP_SCAN`] live nodes within the remaining per-fetch node budget and examines at
/// most [`MAX_X6_GAP_CANDIDATES`] dialog/window candidates. This never fetches anything and never
/// walks an unbounded tree on the dispatcher path. When the live scan is truncated, a candidate
/// cap is hit, or the remaining budget cannot prove the scan, the answer is fail-closed (R5-4).
fn mirror_has_prompt_root(
    dir: &MirrorDirectory,
    app: AppId,
    shell_prompt: bool,
    scan: &mut X6Scan,
) -> bool {
    let Some(handle) = dir.handle(app) else {
        return false;
    };
    let mut candidates: Vec<NodeKey> = Vec::new();
    let mut candidate_cap = false;
    let limit = scan.budget.min(MAX_X6_GAP_SCAN);
    let (hit, truncated) = handle.any_live_checked(limit, |k, s| {
        if k.app != app {
            return false;
        }
        if !scan.take() {
            return true;
        }
        if snapshot_app_secret_mark(s) && !in_private_roots(dir, k, &scan.private_roots) {
            return true;
        }
        if (snapshot_is_modal_dialog(s)
            || (shell_prompt && (snapshot_is_dialog(s) || snapshot_is_window(s))))
            && !in_private_roots(dir, k, &scan.private_roots)
        {
            if candidates.len() < MAX_X6_GAP_CANDIDATES {
                candidates.push(k);
            } else {
                candidate_cap = true;
                return true;
            }
        }
        false
    });
    if truncated || candidate_cap {
        // An incomplete live scan or a candidate set beyond the cap proves nothing: fail closed.
        scan.exhausted = true;
        return true;
    }
    if hit || scan.exhausted {
        return true;
    }
    for k in candidates {
        if mirror_is_prompt_root_in(dir, k, shell_prompt, scan) {
            return true;
        }
        if scan.exhausted {
            // Unprovable candidate set: fail closed.
            return true;
        }
    }
    false
}

/// Is `snap` itself or an ancestor of it inside an X-6 prompt subtree? First trusts the mirror's
/// SECRET marks (the app fusion writer's result), then independently applies the X-6 structural
/// rule so a cold fetch cannot outrun fusion. Walks the reply's parent first, falling back to the
/// cached node's parent; bounded by the engine's maximum depth and one cumulative node budget per
/// fetch. When the mirror ancestry is incomplete (a missing or unreadable ancestor) the answer is
/// fail-closed: the application's live mirror is scanned (bounded) for an X-6 prompt root or a
/// SECRET snapshot (R4-1).
#[cfg(test)]
fn x6_ancestor_is_secret(dir: &MirrorDirectory, snap: &NodeSnapshot, shell_prompt: bool) -> bool {
    x6_ancestor_is_secret_in(dir, snap, shell_prompt, &mut X6Scan::new())
}

/// [`x6_ancestor_is_secret`] with the X-10 private window frames for the fallback's exclusion.
fn x6_ancestor_is_secret_with_roots(
    dir: &MirrorDirectory,
    snap: &NodeSnapshot,
    shell_prompt: bool,
    private_roots: &[NodeKey],
) -> bool {
    let mut scan = X6Scan::new();
    scan.private_roots.extend_from_slice(private_roots);
    x6_ancestor_is_secret_in(dir, snap, shell_prompt, &mut scan)
}

/// Fail-closed secret check for a node snapshot, its X-6 prompt ancestry and X-10 private window:
/// used by the core announcement/live-region path (M-1) so raw user text never reaches speech or
/// braille even when a connector or extension reports a secret node as a live region.
pub(crate) fn mirror_secret_for_snapshot(
    dir: &MirrorDirectory,
    snap: &NodeSnapshot,
    shell_prompt: bool,
) -> bool {
    let private_roots = dir.private_roots(snap.key().app);
    snap.is_sensitive()
        || x6_ancestor_is_secret_with_roots(dir, snap, shell_prompt, &private_roots)
        || snapshot_chain_in_private_roots(dir, snap.key(), snap, &private_roots)
}

/// Is `key` a known X-10 private window frame or inside one? Walks the mirror ancestry bounded;
/// used to keep private-window secret marks from proving an application-wide secret in the
/// X-6 incomplete-ancestry fallback. A missing ancestor (`Miss`) in an application that has a
/// private window root cannot prove the node is outside that window: fail closed (true), bounded
/// by the engine depth. The same holds when the walk hits the depth bound.
fn in_private_roots(dir: &MirrorDirectory, key: NodeKey, roots: &[NodeKey]) -> bool {
    if roots.is_empty() {
        return false;
    }
    let max_hops = usize::try_from(gorca_doc_source_api::limits::MAX_DEPTH).unwrap_or(usize::MAX);
    let mut cur = Some(key);
    for _ in 0..max_hops {
        let Some(k) = cur else { return false };
        if k.app != key.app {
            return false;
        }
        if roots.contains(&k) {
            return true;
        }
        let Lookup::Hit(s) = dir.lookup(k) else {
            return true;
        };
        cur = s.parent();
    }
    true
}

/// ADR-0002 X-10 fail-closed direct-fetch answer: `node` is a document node of a private
/// document (its doc mirror root/ancestry is secret) or inside a known private window frame.
fn private_window_or_doc_secret(
    shared: &Shared,
    node: NodeKey,
    snap: &NodeSnapshot,
    private_roots: &[NodeKey],
) -> bool {
    if let Some((doc, dnode)) = shared.web.join.get(node)
        && let Some(h) = shared.web.docs.get(doc)
        && h.read.with(|d| crate::speakable::secret(d, dnode))
    {
        return true;
    }
    snapshot_chain_in_private_roots(&shared.mirrors, node, snap, private_roots)
}

/// Is `node` (or its ancestor chain starting at the reply's parent, falling back to the cached
/// snapshot's parent) a known X-10 private window frame? Bounded by the engine's maximum depth.
/// When the application has a private window root, an incomplete ancestry chain (a missing
/// ancestor, a cross-application link, or the depth bound) cannot prove the node is outside the
/// private window: fail closed (secret). It returns false only when a complete chain reaches the
/// application root without crossing a private root.
fn snapshot_chain_in_private_roots(
    mirrors: &MirrorDirectory,
    node: NodeKey,
    snap: &NodeSnapshot,
    private_roots: &[NodeKey],
) -> bool {
    if private_roots.is_empty() {
        return false;
    }
    if private_roots.contains(&node) {
        return true;
    }
    let max_hops = usize::try_from(gorca_doc_source_api::limits::MAX_DEPTH).unwrap_or(usize::MAX);
    let mut cur = snap
        .parent()
        .or_else(|| mirrors.lookup(node).hit().and_then(|s| s.parent()));
    for _ in 0..max_hops {
        let Some(k) = cur else { return false };
        if k.app != node.app {
            return true;
        }
        if private_roots.contains(&k) {
            return true;
        }
        let Lookup::Hit(s) = mirrors.lookup(k) else {
            return true;
        };
        cur = s.parent();
    }
    true
}

fn x6_ancestor_is_secret_in(
    dir: &MirrorDirectory,
    snap: &NodeSnapshot,
    shell_prompt: bool,
    scan: &mut X6Scan,
) -> bool {
    let key = snap.key();
    let cached = dir.lookup(key).hit();
    if let Some(s) = &cached
        && (snapshot_sticky_secret(s) || mirror_is_prompt_root_in(dir, key, shell_prompt, scan))
    {
        return true;
    }
    let mut cur = snap
        .parent()
        .or_else(|| cached.as_ref().and_then(|s| s.parent()));
    let max_hops = usize::try_from(gorca_doc_source_api::limits::MAX_DEPTH).unwrap_or(usize::MAX);
    let mut gap = false;
    let mut hops = 0usize;
    while let Some(k) = cur {
        if hops >= max_hops {
            gap = true;
            break;
        }
        hops += 1;
        if k.app != key.app {
            break;
        }
        if !scan.take() {
            gap = true;
            break;
        }
        let Lookup::Hit(s) = dir.lookup(k) else {
            gap = true;
            break;
        };
        if snapshot_sticky_secret(&s) || mirror_is_prompt_root_in(dir, k, shell_prompt, scan) {
            return true;
        }
        cur = s.parent();
    }
    if gap {
        if scan.exhausted {
            return true;
        }
        let hit = mirror_has_prompt_root(dir, key.app, shell_prompt, scan);
        return hit || scan.exhausted;
    }
    false
}

const MAX_READER_RESTARTS: usize = 5;
const RESTART_WINDOW: Duration = Duration::from_secs(10);

/// The Reader lane thread body: its own current-thread runtime, a restart loop (section 6.5:
/// "Reader panic: restarted with state machines reset to NoFocus").
fn reader_lane(
    shared: &Arc<Shared>,
    mut inbox: crate::reader::ReaderInbox,
    fetch_tx: &mpsc::Sender<FetchJob>,
    token: &CancellationToken,
    dead: &CancellationToken,
    max_restarts: usize,
) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!(error = %e, "reader runtime could not be built");
            dead.cancel();
            return;
        }
    };
    let mut restarts: Vec<Instant> = Vec::new();
    // Extension chooser sources are enumerated once per Reader lane, not on every restart:
    // enumerating them instantiates each extension far enough to call `list_sources` (SF-7).
    let mut source_regs: Vec<ChooserSourceReg> = Vec::new();
    if let Some(src) = &shared.ext {
        source_regs.extend(src.chooser_sources());
    }
    if let Some(policy) = &shared.app_policy {
        source_regs.extend(policy.chooser_sources());
    }
    loop {
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rt.block_on(reader_loop(
                shared,
                &mut inbox,
                fetch_tx,
                token,
                &source_regs,
            ));
        }));
        if run.is_ok() {
            return;
        }
        let now = Instant::now();
        restarts.retain(|t| now.saturating_duration_since(*t) < RESTART_WINDOW);
        restarts.push(now);
        bump(&shared.stats.reader_restarts);
        tracing::error!("the reader panicked; restarting it with fresh state");
        if token.is_cancelled() {
            return;
        }
        if restarts.len() > max_restarts {
            dead.cancel();
            return;
        }
        // ADR-0001 section 6.5: a restarted Reader says "gorca restarted".
        let _ = shared
            .senders
            .control
            .try_send(crate::ControlMsg::ReaderRestart);
    }
}

async fn reader_loop(
    shared: &Arc<Shared>,
    inbox: &mut crate::reader::ReaderInbox,
    fetch_tx: &mpsc::Sender<FetchJob>,
    token: &CancellationToken,
    source_regs: &[ChooserSourceReg],
) {
    let mut reader = Reader::new(
        Arc::clone(&shared.epoch),
        Arc::clone(&shared.mirrors),
        ModeKeys::default(),
    )
    .with_focused(Arc::clone(&shared.focused))
    .with_links(Arc::clone(&shared.links))
    .with_settings_cell(Arc::clone(&shared.settings))
    .with_profile_cell(Arc::clone(&shared.profiles))
    .with_viewer_gate(Arc::clone(&shared.viewer_gate))
    .with_web(Arc::clone(&shared.web.docs), Arc::clone(&shared.web.join))
    .with_text_dropped(Arc::clone(&shared.text_dropped))
    .with_lazy_attrs(shared.lazy_attrs)
    .with_cues(Arc::clone(&shared.cues))
    .with_chooser_listener(Arc::new(crate::chooser::ChannelChooserListener::new(
        shared.senders.chooser.clone(),
    )))
    .with_find_listener(Arc::new(crate::find::ChannelFindListener::new(
        shared.senders.find.clone(),
    )))
    .with_startup_notices(shared.startup_notices.clone())
    .with_onboarding_boot(shared.onboarding_boot.clone())
    .with_representation(shared.representation.clone())
    .with_experience(shared.experience.clone())
    .with_map(shared.map.clone());
    if let Some(plugins) = &shared.web.plugins {
        reader = reader.with_plugins(Arc::clone(plugins));
    }
    if let Some(out) = &shared.braille {
        reader = reader.with_braille_out(Arc::clone(out));
    }
    if let Some(sink) = &shared.presentation {
        reader = reader.with_presentation_sink(Arc::clone(sink));
    }
    let probe = shared.reader_probe.clone();
    if let Some(p) = &probe {
        p.check_test_panic();
    }
    if let Some(log) = &shared.present_log {
        reader = reader.with_present_log(Arc::clone(log));
    }
    reader = reader.with_sources(Arc::clone(&shared.sources));
    if let Some(src) = &shared.ext {
        reader = reader.with_ext(Arc::clone(src));
    }
    if let Some(p) = &shared.app_policy {
        reader = reader.with_app_policy(Arc::clone(p));
    }
    for reg in source_regs {
        let make = Arc::clone(&reg.make);
        reader.register_chooser_source(&reg.name, move || make());
    }
    if let Some(p) = &shared.term_provider {
        reader = reader.with_term_provider(Arc::clone(p));
    }
    // N1: every armed deadline stays armed until it fires (a set, not one slot).
    let mut timers: std::collections::BTreeSet<Instant> = std::collections::BTreeSet::new();
    // Review fetches, builds and actions: each in a task this loop owns (aborted with it).
    let mut review_tasks: JoinSet<()> = JoinSet::new();
    // Desktop reads (windows, notices, the OSD level) have their own bound, so slow or hostile
    // applications can never use up the slots of the user's review keys (M-3).
    let mut desktop_tasks: JoinSet<()> = JoinSet::new();
    // Text fetches, likewise: bounded, owned here, aborted with the loop (ADR-0007 TW-5).
    let mut text_tasks: JoinSet<()> = JoinSet::new();
    // Pointer calls (ADR-0025): one task per request, bounded, plus the availability forwarder.
    let mut pointer_tasks: JoinSet<()> = JoinSet::new();
    if let Some(sink) = &shared.pointer {
        pointer_tasks.spawn(forward_pointer_availability(
            Arc::clone(sink),
            shared.senders.control.clone(),
        ));
    }
    // Clipboard calls (ADR-0021 I-2): at most one in flight in the Reader's queue; each task is
    // bounded by its deadline and owned here.
    let mut clipboard_tasks: JoinSet<()> = JoinSet::new();
    // The owner-change watch is one more owned task: dropping it (Reader loop end) cancels the
    // sink's watch future.
    let mut clipboard_watch: JoinSet<()> = JoinSet::new();
    if let Some(sink) = &shared.clipboard {
        let tx = shared.senders.background.clone();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = tx.try_send(crate::reader::BackgroundMsg::Clipboard(
                crate::clipboard::ClipboardMsg::OwnerChanged,
            ));
        });
        clipboard_watch.spawn({
            let sink = Arc::clone(sink);
            async move { sink.watch_owner(notify).await }
        });
    }
    loop {
        let msg = tokio::select! {
            biased;
            () = token.cancelled() => {
                tracing::info!(text = ?reader.text_counters(), "reader text counters");
                tracing::info!(terminal = ?reader.terminal_counters(), reads = ?reader.terminal_reads(), "reader terminal counters");
                tracing::info!(braille = ?reader.braille_counters(), "reader braille counters");
                return;
            }
            () = async {
                match &probe {
                    Some(p) => p.wait().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                if let Some(p) = &probe {
                    p.answer();
                }
                continue;
            }
            Some(_) = review_tasks.join_next(), if !review_tasks.is_empty() => continue,
            Some(_) = desktop_tasks.join_next(), if !desktop_tasks.is_empty() => continue,
            Some(_) = text_tasks.join_next(), if !text_tasks.is_empty() => continue,
            Some(_) = pointer_tasks.join_next(), if !pointer_tasks.is_empty() => continue,
            Some(_) = clipboard_tasks.join_next(), if !clipboard_tasks.is_empty() => continue,
            Some(_) = clipboard_watch.join_next(), if !clipboard_watch.is_empty() => continue,
            m = inbox.next() => match m {
                Some(m) => m,
                None => return,
            },
            () = sleep_until(timers.first().copied()), if !timers.is_empty() => {
                let now = Instant::now();
                while timers.first().is_some_and(|t| *t <= now) {
                    timers.pop_first();
                }
                ReaderMsg::Timer
            }
        };
        match &msg {
            ReaderMsg::Focus(crate::reader::FocusLaneMsg::FocusChanged { .. }) => {
                bump(&shared.stats.focus_requests);
                gorca_rt::EVENTS.record(gorca_rt::EventKind::Focus);
            }
            ReaderMsg::Reply(_) => {
                gorca_rt::EVENTS.record(gorca_rt::EventKind::FetchReply);
            }
            ReaderMsg::ChooserPage(_)
            | ReaderMsg::Find(_)
            | ReaderMsg::Key(_)
            | ReaderMsg::Focus(_)
            | ReaderMsg::Background(_)
            | ReaderMsg::Mode(_)
            | ReaderMsg::Control(_)
            | ReaderMsg::Review(_)
            | ReaderMsg::Text(_)
            | ReaderMsg::Doc(_)
            | ReaderMsg::Braille(_)
            | ReaderMsg::Timer => {}
        }
        let before = shared.epoch.current();
        let effects = reader.handle(msg, Instant::now());
        if shared.epoch.current() != before {
            // E-2: wake the speech lane first, so stale speech stops before anything new starts.
            shared.speech.notify_epoch();
        }
        for e in effects {
            match e {
                ReaderEffect::Speak(intent) => {
                    bump(&shared.stats.utterances);
                    gorca_rt::EVENTS.record(gorca_rt::EventKind::SpeechSubmit);
                    shared.speech.submit(reader.symbolize(intent.utterance));
                }
                ReaderEffect::PreviewVoice { intent, voice } => {
                    bump(&shared.stats.utterances);
                    gorca_rt::EVENTS.record(gorca_rt::EventKind::SpeechSubmit);
                    shared
                        .speech
                        .submit_preview(reader.symbolize(intent.utterance), voice);
                }
                ReaderEffect::Cue(cue) => {
                    // A missed cue is not worth a stall: the sink never blocks and errors drop.
                    if reader.cues_available() && shared.cues.play(cue).is_ok() {
                        bump(&shared.stats.cues);
                    }
                }
                ReaderEffect::Fetch {
                    node,
                    mask,
                    class,
                    epoch,
                    kind,
                } => {
                    gorca_rt::EVENTS.record(gorca_rt::EventKind::FetchRequest);
                    let job = FetchJob {
                        node,
                        mask,
                        class,
                        epoch,
                        kind,
                        issued_at: shared.mirrors.bump_seq(node.app),
                    };
                    if fetch_tx.try_send(job).is_err() {
                        bump(&shared.stats.fetch_refused);
                        let q = QueryReply {
                            node,
                            epoch,
                            kind,
                            result: Err(BackendError::Busy),
                        };
                        let _ = shared.senders.replies.try_send(q);
                    }
                }
                ReaderEffect::Demand { node, why, outcome } => {
                    if let Some(h) = shared.apps.get(node.app) {
                        let _ = h.fill.try_send(FillMsg::Demand { node, why, outcome });
                    }
                }
                ReaderEffect::FocusSettled { node } => {
                    if let Some(h) = shared.apps.get(node.app) {
                        let _ = h.fill.try_send(FillMsg::FocusSettled { node });
                    }
                }
                ReaderEffect::ArmTimer(at) => {
                    // Deadlines within a millisecond share one wake; the set is bounded.
                    if timers.len() < MAX_TIMERS {
                        timers.insert(at);
                    } else if let Some(last) = timers.last().copied()
                        && at < last
                    {
                        // Full: the farthest deadline gives way to a nearer one. Every subsystem re-arms its own
                        // pending deadline when the Reader timer fires (N1), so nothing due soon is ever lost,
                        // in particular not the drag-lock release (ADR-0025 MI-6).
                        timers.pop_last();
                        timers.insert(at);
                    }
                }
                ReaderEffect::QueryActiveWindowFocus => {
                    tracing::debug!("active-window focus query is not implemented in this slice");
                }
                ReaderEffect::SetGrabSet(set) => {
                    shared.grabs.send_replace(set);
                }
                ReaderEffect::SpeechCtl(ctl) => shared.speech.control(ctl),
                ReaderEffect::Pointer(req) => spawn_pointer(&mut pointer_tasks, shared, req),
                ReaderEffect::Config(req) => {
                    gorca_rt::EVENTS.record(gorca_rt::EventKind::Config);
                    send_config(shared, req);
                }
                ReaderEffect::Daemon(req) => send_daemon(shared, req),
                ReaderEffect::Web(w) => exec_web(shared, w),
                ReaderEffect::SayAllChunk { intent, first } => {
                    bump(&shared.stats.utterances);
                    shared.speech.submit_say_all(intent.utterance, first);
                }
                ReaderEffect::TextFetch {
                    req,
                    op,
                    class,
                    epoch,
                } => spawn_text(&mut text_tasks, shared, req, op, class, epoch),
                e @ (ReaderEffect::ReviewNav { .. }
                | ReaderEffect::ReviewBuild(_)
                | ReaderEffect::ReviewRevalidate { .. }
                | ReaderEffect::ReviewStatusBar { .. }
                | ReaderEffect::ReviewAct { .. }
                | ReaderEffect::PointerAt(_)) => spawn_review(&mut review_tasks, shared, e),
                ReaderEffect::Desktop(d) => spawn_desktop(&mut desktop_tasks, shared, d),
                ReaderEffect::Clipboard(e) => spawn_clipboard(&mut clipboard_tasks, shared, e),
                ReaderEffect::Braille(e) => {
                    if let Some(out) = &shared.braille {
                        match e {
                            crate::reader::BrailleEffect::Show(p) => out.show(p),
                            crate::reader::BrailleEffect::Configure(c) => out.configure(c),
                            crate::reader::BrailleEffect::Ctl(c) => out.control(c),
                        }
                    }
                }
            }
        }
    }
}

/// The app side of a desktop effect (windows, notifications; M4b): a task bounded by request
/// deadlines whose outcome goes to the Reader on the background lane. An app that is gone, hung
/// or refusing answers with nothing, so the Reader keeps what it has (I-4).
/// Queue a request for the config task. A prewarm is dropped first (the Reader folds on a
/// miss); a save that cannot be queued is answered as failed, so the Reader never waits for it.
fn send_daemon(shared: &Shared, req: DaemonRequest) {
    let label = format!("{req:?}");
    if shared.daemon.try_send(req).is_err() {
        tracing::warn!(request = %label, "daemon request dropped: queue full");
    }
}

fn send_config(shared: &Shared, req: ConfigRequest) {
    if matches!(req, ConfigRequest::Prewarm(_)) && shared.config.capacity() <= CONFIG_RESERVED {
        return;
    }
    let failed_save = match &req {
        ConfigRequest::SaveProfiles(r) => Some((r.id, Some(r.kind.clone()))),
        ConfigRequest::SaveInputProfile(r) => Some((r.id, None)),
        ConfigRequest::Reload | ConfigRequest::Save(_) | ConfigRequest::Prewarm(_) => None,
    };
    if shared.config.try_send(req).is_err() {
        tracing::warn!("config request queue full; dropped a request");
        if let Some((id, kind)) = failed_save {
            let msg = match kind {
                Some(kind) => {
                    let answer = crate::ProfilesSaved {
                        id,
                        plan: None,
                        outcome: crate::ProfileSaveOutcome::Failed { done: 0 },
                        kind,
                    };
                    crate::SettingsMsg::ProfilesSaved(Arc::new(answer))
                }
                None => crate::SettingsMsg::InputProfileSaved(Arc::new(crate::InputProfileSaved {
                    id,
                    outcome: crate::InputProfileOutcome::Failed,
                    profiles: None,
                })),
            };
            let _ = shared
                .senders
                .control
                .try_send(crate::ControlMsg::Settings(msg));
        }
    }
}

fn spawn_desktop(set: &mut JoinSet<()>, shared: &Arc<Shared>, d: crate::present::DesktopEffect) {
    use crate::present::{DesktopEffect, fetch_level, fetch_window};
    use crate::reader::BackgroundMsg;
    let app = match &d {
        DesktopEffect::Battery { epoch } => {
            // No application is involved: one read of the power source under its deadline.
            if !desktop_has_room(set) {
                return;
            }
            let epoch = *epoch;
            let tx = shared.senders.background.clone();
            set.spawn(async move {
                let info = match crate::quick::power_source() {
                    Some(src) => tokio::time::timeout(crate::quick::BATTERY_DEADLINE, src.read())
                        .await
                        .ok()
                        .flatten(),
                    None => None,
                };
                if tx.try_send(BackgroundMsg::Battery { info, epoch }).is_err() {
                    tracing::warn!("reader background queue full; dropped a battery result");
                }
            });
            return;
        }
        DesktopEffect::Window { window } => window.app,
        DesktopEffect::Notice { node, .. } | DesktopEffect::Level { node } => node.app,
    };
    if !desktop_has_room(set) {
        return;
    }
    let io = match (shared.apps.get(app), shared.mirrors.handle(app)) {
        (Some(h), Some(mirror)) if h.admits.load(Ordering::Acquire) => {
            Some(crate::review::ReviewIo {
                requests: h.requests,
                fill: h.fill,
                health: Some(h.health),
                mirror,
                clock: shared.clock.clone(),
                next_req: Arc::clone(&shared.next_req),
                limits: crate::review::ReviewLimits::default(),
                static_leaves_repeat: shared.mirrors.edit_quirks(app).text_leaves_repeat_parent,
                partial_pages: Arc::default(),
            })
        }
        _ => None,
    };
    let Some(io) = io else { return };
    let tx = shared.senders.background.clone();
    set.spawn(async move {
        let msg = match d {
            DesktopEffect::Window { window } => {
                BackgroundMsg::Window(fetch_window(&io, window).await)
            }
            DesktopEffect::Level { node } => BackgroundMsg::LevelRead {
                info: fetch_level(&io, node).await,
            },
            DesktopEffect::Notice { node, .. } => BackgroundMsg::Notice {
                info: fetch_window(&io, node).await,
            },
            DesktopEffect::Battery { .. } => return,
        };
        if tx.try_send(msg).is_err() {
            tracing::warn!("reader background queue full; dropped a desktop result");
        }
    });
}

/// Clipboard tasks in flight at once. The Reader's queue allows one; the bound guards a bug.
const CLIPBOARD_TASKS_MAX: usize = 2;

/// The runtime side of one clipboard effect: call the sink under its deadline and send the answer
/// back on the background lane. Content is never logged; a sink that hangs is abandoned at the
/// deadline (`with_deadline` drops the future).
fn spawn_clipboard(
    set: &mut JoinSet<()>,
    shared: &Arc<Shared>,
    eff: crate::clipboard::ClipboardEffect,
) {
    use crate::clipboard::{ClipError, ClipboardEffect, ClipboardMsg, ClipboardOutcome};
    use crate::reader::BackgroundMsg;
    if set.len() >= CLIPBOARD_TASKS_MAX {
        let req = match &eff {
            ClipboardEffect::Set { req, .. } | ClipboardEffect::Get { req, .. } => *req,
        };
        if shared
            .senders
            .background
            .try_send(BackgroundMsg::Clipboard(ClipboardMsg::Done {
                req,
                result: Err(ClipError::Busy),
            }))
            .is_err()
        {
            tracing::warn!("reader background queue full; dropped a clipboard busy answer");
        }
        return;
    }
    let sink = shared.clipboard.clone();
    let tx = shared.senders.background.clone();
    set.spawn(async move {
        let (req, result) = match eff {
            ClipboardEffect::Set {
                req,
                text,
                deadline,
            } => {
                let result = match &sink {
                    Some(sink) => {
                        if deadline.expired(std::time::Instant::now()) {
                            Err(ClipError::Timeout)
                        } else {
                            match gorca_rt::with_deadline(
                                deadline,
                                sink.set_text(req, text, deadline),
                            )
                            .await
                            {
                                Ok(Ok(())) => Ok(ClipboardOutcome::Written),
                                Ok(Err(e)) => Err(e),
                                Err(_) => Err(ClipError::Timeout),
                            }
                        }
                    }
                    None => Err(ClipError::Unavailable),
                };
                (req, result)
            }
            ClipboardEffect::Get { req, deadline } => {
                let result = match &sink {
                    Some(sink) => {
                        if deadline.expired(std::time::Instant::now()) {
                            Err(ClipError::Timeout)
                        } else {
                            match gorca_rt::with_deadline(deadline, sink.get_text(req, deadline))
                                .await
                            {
                                Ok(Ok(text)) => Ok(ClipboardOutcome::Text(text)),
                                Ok(Err(e)) => Err(e),
                                Err(_) => Err(ClipError::Timeout),
                            }
                        }
                    }
                    None => Err(ClipError::Unavailable),
                };
                (req, result)
            }
        };
        if tx
            .try_send(BackgroundMsg::Clipboard(ClipboardMsg::Done { req, result }))
            .is_err()
        {
            tracing::warn!("reader background queue full; dropped a clipboard result");
        }
    });
}

/// Retry slots for X-10 secret-window marks that found a full app fill queue. The mark is a
/// privacy guarantee, so a rare full queue parks a bounded retry instead of dropping it.
const MAX_SECRET_WINDOW_RETRIES: usize = 4;
static SECRET_WINDOW_RETRIES: AtomicUsize = AtomicUsize::new(0);

/// Fail-closed X-5 latch notification from the fetch dispatcher: update the directory and the
/// live mirror graph metadata, notify open documents, and revoke every derived preview cache
/// immediately (ADR-0002 X-5, ADR-0036 §5.3–5.4).
fn note_x5_sensitive(shared: &Shared, app: AppId) {
    shared.mirrors.mark_app_sensitive(app);
    if let Some(handle) = shared.mirrors.handle(app) {
        handle.mark_app_sensitive();
    }
    let _ = shared.web.docs.notify_sensitive(app);
    if shared.representation.is_enabled() {
        let _ = shared.representation.bump_epoch();
        let _ = shared
            .senders
            .background
            .try_send(crate::reader::BackgroundMsg::PrivacyRevoked);
    }
}

/// ADR-0002 X-10: record a private browser window on the app handle (direct-fetch guard) and ask
/// the app actor to mark its mirror subtree sticky secret. If the fill queue is full, retry off
/// the caller's thread for a bounded time; the mark is never silently dropped.
fn send_secret_window(shared: &Shared, window: NodeKey) {
    let Some(h) = shared.apps.get(window.app) else {
        return;
    };
    if let Ok(mut roots) = h.private_windows.lock() {
        roots.insert(window);
    } else {
        tracing::warn!(app = ?window.app, "X-10 private-window set poisoned");
    }
    shared.mirrors.mark_private_window(window);
    if shared.representation.is_enabled() {
        let _ = shared.representation.bump_epoch();
        let _ = shared
            .senders
            .background
            .try_send(crate::reader::BackgroundMsg::PrivacyRevoked);
    }
    let msg = match h.fill.try_send(FillMsg::SecretWindow { window }) {
        Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => return,
        Err(mpsc::error::TrySendError::Full(msg)) => msg,
    };
    if SECRET_WINDOW_RETRIES.fetch_add(1, Ordering::AcqRel) >= MAX_SECRET_WINDOW_RETRIES {
        SECRET_WINDOW_RETRIES.fetch_sub(1, Ordering::AcqRel);
        tracing::warn!("X-10 secret-window mark dropped: fill queue full and retries busy");
        return;
    }
    let tx = h.fill.clone();
    let spawned = tokio::runtime::Handle::try_current().map(|rt| {
        rt.spawn(async move {
            let dl =
                gorca_rt::Deadline(std::time::Instant::now() + std::time::Duration::from_secs(2));
            let sent = gorca_rt::with_deadline(dl, tx.send(msg)).await;
            if !matches!(sent, Ok(Ok(()))) {
                tracing::warn!("X-10 secret-window mark dropped: fill queue stayed full");
            }
            SECRET_WINDOW_RETRIES.fetch_sub(1, Ordering::AcqRel);
        })
    });
    if spawned.is_err() {
        SECRET_WINDOW_RETRIES.fetch_sub(1, Ordering::AcqRel);
        tracing::warn!("X-10 secret-window mark dropped: fill queue full without a runtime");
    }
}

/// Browse-mode effects of the Reader: fire and forget, never awaited (BI-1).
fn exec_web(shared: &Shared, w: WebEffect) {
    match w {
        WebEffect::Ensure { focus } => {
            let _ = shared.web.hub.try_send(HubMsg::Ensure { focus });
        }
        WebEffect::Activity { doc, awake } => {
            if let Some(h) = shared.web.docs.get(doc) {
                let a = if awake {
                    Activity::Awake
                } else {
                    Activity::Dormant
                };
                if h.ctl.try_send(DocCtl::Activity(a)).is_err() {
                    bump(&shared.web.counters.controls_dropped);
                }
            }
        }
        WebEffect::SecretWindow { window } => send_secret_window(shared, window),
        WebEffect::Relatch { app } => {
            let _ = shared.web.hub.try_send(HubMsg::Relatch { app });
        }
        WebEffect::Select {
            doc,
            node,
            act,
            req,
        } => {
            let sent = shared
                .web
                .docs
                .get(doc)
                .is_some_and(|h| h.ctl.try_send(DocCtl::Select { req, node, act }).is_ok());
            if !sent {
                bump(&shared.web.counters.controls_dropped);
                // The Reader waits for this request: say it failed.
                let _ = shared.senders.docs.try_send(DocNotice::SelectionDone {
                    doc,
                    req,
                    outcome: SelOutcome::Failed,
                });
            }
        }
        WebEffect::ProbeActions { doc, nodes, req } => {
            if shared
                .web
                .docs
                .get(doc)
                .is_none_or(|h| h.ctl.try_send(DocCtl::ProbeActions { req, nodes }).is_err())
            {
                bump(&shared.web.counters.controls_dropped);
                // The Reader waits for this request: end it.
                let _ = shared.senders.docs.try_send(DocNotice::Probed {
                    doc,
                    req,
                    none: Vec::new(),
                });
            }
        }
        WebEffect::Label {
            doc,
            node,
            role,
            req,
        } => {
            if shared
                .web
                .docs
                .get(doc)
                .is_none_or(|h| h.ctl.try_send(DocCtl::Label { req, node, role }).is_err())
            {
                bump(&shared.web.counters.controls_dropped);
            }
        }
        WebEffect::Act { doc, node, act } => {
            if let Some(h) = shared.web.docs.get(doc)
                && h.ctl.try_send(DocCtl::Act { node, act }).is_err()
            {
                bump(&shared.web.counters.controls_dropped);
            }
        }
    }
}

/// Most review tasks in flight at once (a held review key queues behind the Reader's own
/// pending-operation rule long before this).
const REVIEW_TASKS_MAX: usize = 32;
/// Most desktop reads in flight at once; over it the read is dropped (the Reader keeps what it
/// has), never a review task refused.
const DESKTOP_TASKS_MAX: usize = 16;

/// Pointer requests in flight at once (ADR-0025 EX-3 bounds the sink's own queue; this bounds the tasks).
const POINTER_TASKS_MAX: usize = 16;
/// One pointer call (ADR-0025 EX-2).
const POINTER_CALL: Duration = Duration::from_millis(150);
/// Whole `mouse.review_to_pointer` command (ADR-0025 EX-2); the hit-test descent itself is
/// bounded by `review::build::HIT_TEST` (250 ms, ADR-0035 2.9).
const REVIEW_TO_POINTER: Duration = Duration::from_millis(500);

/// A review IO for one app (the app actor's channels + mirror), for the hit-test task.
fn pointer_review_io(shared: &Shared, app: gorca_model::AppId) -> Option<crate::review::ReviewIo> {
    let h = shared.apps.get(app)?;
    if !h.admits.load(Ordering::Acquire) {
        return None;
    }
    let mirror = shared.mirrors.handle(app)?;
    Some(crate::review::ReviewIo {
        requests: h.requests,
        fill: h.fill,
        health: Some(h.health),
        mirror,
        clock: shared.clock.clone(),
        next_req: Arc::clone(&shared.next_req),
        limits: crate::review::ReviewLimits::default(),
        static_leaves_repeat: shared.mirrors.edit_quirks(app).text_leaves_repeat_parent,
        partial_pages: Arc::default(),
    })
}

struct InverseCandidate {
    r#match: crate::review::pointer::InverseMatch,
    surface: gorca_model::NodeKey,
    io: crate::review::ReviewIo,
    ax: f64,
    ay: f64,
}

/// Bounded scan of an application's live mirror snapshots for `review_to_pointer` candidates.
const POINTER_LIVE_SCAN: usize = 4_096;

/// Windows of the applications owning the pointer window, for the inverse match. The desktop
/// listing is zero-IPC and needs a mirrored `Known` child list under each application root; a
/// real application root that was never expanded (its snapshot still has only a child count) is
/// resolved from the live surface snapshots instead, so the pointer can still be matched back to
/// its window.
fn pointer_surfaces(shared: &Shared, apps: &[gorca_model::AppId]) -> Vec<gorca_model::NodeKey> {
    let listed = crate::review::desktop::surfaces(&shared.mirrors);
    let mut out: Vec<gorca_model::NodeKey> = Vec::new();
    for &app in apps {
        let mut found: Vec<gorca_model::NodeKey> = Vec::new();
        shared.mirrors.any_live(app, POINTER_LIVE_SCAN, |k, snap| {
            if crate::review::collect::is_surface_role(crate::present::entry_of(snap).sem.role) {
                found.push(k);
            }
            false
        });
        // Always merge the zero-IPC desktop listing: the live scan is capped at
        // POINTER_LIVE_SCAN and a large app may hold its pointer window outside the cap
        // even though it found another surface role (R9-S4). Scanned surfaces come first;
        // listed fallback roots/kids are searched after them under the 500 ms command budget
        // and the desktop listing's own caps (MAX_SURFACES, MAX_CHILD_SCAN) stay in force.
        found.extend(listed.iter().copied().filter(|k| k.app == app));
        for k in found {
            if !out.contains(&k) {
                out.push(k);
            }
        }
    }
    out
}

/// `mouse.review_to_pointer` (ADR-0035 2.9, ADR-0025 MO-6): read the pointer window, match it
/// backwards to the AT-SPI surface (WM-1..4 reversed), hit-test that surface (250 ms) and answer
/// the deepest native node with the point in the surface's coordinate space within the 500 ms
/// command budget. Nothing is injected. Any failure to find or hit a surface is `Ok(None)`
/// ("no location").
async fn hit_review(
    sink: &dyn gorca_output_api::PointerSink,
    shared: &Shared,
) -> Result<Option<crate::commands::PointerHit>, gorca_output_api::PointerError> {
    use crate::review::build;
    use crate::review::pointer::{InverseMatch, invert_window, select_inverse};
    use gorca_model::{AppId, Point};
    let total = gorca_rt::Deadline(Instant::now() + REVIEW_TO_POINTER);
    let ptr_dl = gorca_rt::Deadline(total.0.min(Instant::now() + POINTER_CALL));
    let pw = match gorca_rt::with_deadline(ptr_dl, sink.pointer_window(ptr_dl)).await {
        Ok(r) => r?,
        Err(_) => return Err(gorca_output_api::PointerError::Timeout),
    };
    let to_point = |x: f64, y: f64| Point {
        #[allow(clippy::cast_possible_truncation)]
        x: x.round().clamp(-1.0e6, 1.0e6) as i32,
        #[allow(clippy::cast_possible_truncation)]
        y: y.round().clamp(-1.0e6, 1.0e6) as i32,
    };
    if pw.pos.window == 0 {
        // Shell UI: hit-test the verified Shell application root with stage coordinates.
        let Some(app) = shared.apps.all().into_iter().find(|a| {
            shared
                .apps
                .get(*a)
                .is_some_and(|h| h.info.load().verified_shell)
        }) else {
            return Ok(None);
        };
        let Some(io) = pointer_review_io(shared, app) else {
            return Ok(None);
        };
        let root = shared
            .mirrors
            .app_root(app)
            .or_else(|| shared.apps.get(app).and_then(|h| h.info.load().root));
        let Some(root) = root else {
            return Ok(None);
        };
        let point = to_point(pw.pos.x, pw.pos.y);
        let hit = match gorca_rt::with_deadline(total, build::hit_test(&io, root, point)).await {
            Ok(Ok(hit)) => hit,
            Ok(Err(_)) | Err(_) => None,
        };
        return Ok(hit.map(|hit| crate::commands::PointerHit {
            surface: root,
            hit,
            point: (pw.pos.x, pw.pos.y),
            stage: true,
        }));
    }
    let Some(win) = pw.window.as_ref() else {
        return Ok(None);
    };
    if !win.visible || win.minimized {
        return Err(gorca_output_api::PointerError::NotVisible);
    }
    // WM-1 backwards: only applications whose process owns that window.
    let apps: Vec<AppId> = shared
        .apps
        .all()
        .into_iter()
        .filter(
            |a| matches!(shared.mirrors.owner(*a), crate::directory::Owner::Pid(p) if p == win.pid),
        )
        .collect();
    if apps.is_empty() {
        return Ok(None);
    }
    let mut candidates: Vec<InverseCandidate> = Vec::new();
    for surface in pointer_surfaces(shared, &apps) {
        if total.expired(Instant::now()) {
            break;
        }
        let Some(io) = pointer_review_io(shared, surface.app) else {
            continue;
        };
        let Ok(Ok(target)) = gorca_rt::with_deadline(
            total,
            build::locate(
                &io,
                surface,
                None,
                false,
                gorca_connector_api::LocateAim::Centre,
            ),
        )
        .await
        else {
            continue;
        };
        let gorca_output_api::PointTarget::Window { top, .. } = target else {
            continue;
        };
        let Some((ax, ay)) = invert_window(&top, win, &pw.pos) else {
            continue;
        };
        candidates.push(InverseCandidate {
            r#match: InverseMatch {
                title_eq: top.title == win.title,
                active: top.active,
            },
            surface,
            io,
            ax,
            ay,
        });
    }
    // WM-3 backwards over the candidates before any hit test (R7 M4): prefer equal titles,
    // then the focused window only when the AT-SPI toplevel is active, still ambiguous =>
    // no location. Exactly one selected surface is hit-tested; a miss, error or timeout is
    // never retried on another candidate.
    let matches: Vec<InverseMatch> = candidates.iter().map(|c| c.r#match).collect();
    let Some(selected) = select_inverse(&matches, win.focused) else {
        return Ok(None);
    };
    let Some(candidate) = candidates.into_iter().nth(selected) else {
        return Ok(None);
    };
    if total.expired(Instant::now()) {
        return Ok(None);
    }
    let point = to_point(candidate.ax, candidate.ay);
    if let Ok(Ok(Some(hit))) = gorca_rt::with_deadline(
        total,
        build::hit_test(&candidate.io, candidate.surface, point),
    )
    .await
    {
        return Ok(Some(crate::commands::PointerHit {
            surface: candidate.surface,
            hit,
            point: (candidate.ax, candidate.ay),
            stage: false,
        }));
    }
    Ok(None)
}

/// Mirror the sink's availability watch into the Reader (the runtime gate, ADR-0025 RG-5).
async fn forward_pointer_availability(
    sink: Arc<dyn gorca_output_api::PointerSink>,
    control: mpsc::Sender<crate::ControlMsg>,
) {
    let mut rx = sink.availability();
    if let Some(h) = sink.permission_hint() {
        let _ = control.send(crate::ControlMsg::PointerHint(h)).await;
    }
    loop {
        let a = *rx.borrow_and_update();
        let msg = crate::ControlMsg::Pointer(crate::PointerMsg::Avail(a));
        if control.send(msg).await.is_err() {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// Run one pointer request against the sink; the answer goes back to the Reader as a message
/// (EX-1: nothing here is on the key to speech path).
fn spawn_pointer(tasks: &mut JoinSet<()>, shared: &Arc<Shared>, req: crate::PointerReq) {
    use gorca_output_api::{ButtonAct, PointerAvail, PointerError};
    let reply =
        move |result| crate::ControlMsg::PointerReply(crate::PointerReply { id: req.id, result });
    let Some(sink) = shared.pointer.clone() else {
        let r = Err(PointerError::Unavailable(PointerAvail::Absent));
        let _ = shared.senders.control.try_send(reply(r));
        return;
    };
    // The first task is the availability forwarder: it does not count.
    if tasks.len() > POINTER_TASKS_MAX {
        let _ = shared
            .senders
            .control
            .try_send(reply(Err(PointerError::Busy)));
        return;
    }
    let control = shared.senders.control.clone();
    let shared_task = Arc::clone(shared);
    tasks.spawn(async move {
        use crate::PointerDone as D;
        let d = gorca_rt::Deadline(Instant::now() + POINTER_CALL);
        let result = match req.op {
            crate::PointerOp::Click(b, act) => sink.button(b, act, d).await.map(D::Outcome),
            crate::PointerOp::Press(b) => sink.button(b, ButtonAct::Press, d).await.map(D::Outcome),
            crate::PointerOp::Release(b) => {
                sink.button(b, ButtonAct::Release, d).await.map(D::Outcome)
            }
            crate::PointerOp::ReleaseAll => sink.release_all(d).await.map(D::Released),
            crate::PointerOp::Position => sink.position(d).await.map(D::Pos),
            crate::PointerOp::Hit => hit_review(sink.as_ref(), &shared_task).await.map(D::Hit),
        };
        let _ = control.send(reply(result)).await;
    });
}

fn review_has_room(review_tasks: &JoinSet<()>) -> bool {
    review_tasks.len() < REVIEW_TASKS_MAX
}

fn desktop_has_room(desktop_tasks: &JoinSet<()>) -> bool {
    desktop_tasks.len() < DESKTOP_TASKS_MAX
}
/// Soft deadlines of a model build (ADR-0006 6.8): the key press waits for the first, the
/// continuation runs in the background.
const BUILD_FIRST: Duration = Duration::from_millis(120);
const BUILD_MORE: Duration = Duration::from_millis(300);
/// Background passes after the first one while a build keeps finding more.
const BUILD_CONTINUATIONS: usize = 8;

/// The app side of one review effect (ADR-0006 9): a task bounded by request deadlines whose
/// outcome goes to the Reader as a `ReviewMsg`. An app that is gone, hung or refusing answers
/// at once so the Reader degrades instead of waiting (I-4).
fn spawn_review(set: &mut JoinSet<()>, shared: &Arc<Shared>, e: ReaderEffect) {
    use crate::review::build::{self, BuildSpec};
    use crate::review::model::TruncWhy;
    use crate::review::{BuildError, Completeness, NavFetchError, ReviewIo, ReviewMsg, RrVerdict};
    use gorca_mirror::MirrorRead as _;
    let app = match &e {
        ReaderEffect::ReviewNav { op, .. } => op.node().app,
        ReaderEffect::ReviewBuild(b) => b.surface.app,
        ReaderEffect::ReviewRevalidate { app, .. } => *app,
        ReaderEffect::ReviewStatusBar { root, .. } => root.app,
        ReaderEffect::ReviewAct { act, .. } => action_node(act).app,
        ReaderEffect::PointerAt(r) => r.node.app,
        ReaderEffect::Speak(_)
        | ReaderEffect::PreviewVoice { .. }
        | ReaderEffect::Cue(_)
        | ReaderEffect::Fetch { .. }
        | ReaderEffect::Demand { .. }
        | ReaderEffect::FocusSettled { .. }
        | ReaderEffect::QueryActiveWindowFocus
        | ReaderEffect::ArmTimer(_)
        | ReaderEffect::SetGrabSet(_)
        | ReaderEffect::Pointer(_)
        | ReaderEffect::SpeechCtl(_)
        | ReaderEffect::TextFetch { .. }
        | ReaderEffect::SayAllChunk { .. }
        | ReaderEffect::Config(_)
        | ReaderEffect::Daemon(_)
        | ReaderEffect::Desktop(_)
        | ReaderEffect::Clipboard(_)
        | ReaderEffect::Web(_)
        | ReaderEffect::Braille(_) => return,
    };
    let tx = shared.senders.review.clone();
    let io = match (shared.apps.get(app), shared.mirrors.handle(app)) {
        (Some(h), Some(mirror)) if h.admits.load(Ordering::Acquire) && review_has_room(set) => {
            Some(ReviewIo {
                requests: h.requests,
                fill: h.fill,
                health: Some(h.health),
                mirror,
                clock: shared.clock.clone(),
                next_req: Arc::clone(&shared.next_req),
                limits: crate::review::ReviewLimits::default(),
                static_leaves_repeat: shared.mirrors.edit_quirks(app).text_leaves_repeat_parent,
                partial_pages: Arc::default(),
            })
        }
        _ => None,
    };
    let send = move |m: ReviewMsg| {
        if tx.try_send(m).is_err() {
            tracing::warn!("reader review queue full; dropped a review result");
        }
    };
    match e {
        ReaderEffect::ReviewNav { req, op } => {
            set.spawn(async move {
                let result = match io {
                    Some(io) => build::nav_fetch(&io, op).await,
                    None => Err(NavFetchError::Refused),
                };
                send(ReviewMsg::NavFetched { req, result });
            });
        }
        ReaderEffect::ReviewBuild(b) => {
            set.spawn(async move {
                let Some(io) = io else {
                    send(ReviewMsg::Built {
                        build: b.build,
                        result: Err(BuildError::Refused),
                    });
                    return;
                };
                let first = build::build_model(
                    &io,
                    BuildSpec {
                        surface: b.surface,
                        dirty: b.dirty.clone(),
                        prev: b.prev.clone(),
                        budget: if b.interactive {
                            BUILD_FIRST
                        } else {
                            BUILD_MORE
                        },
                        class: if b.interactive {
                            BudgetClass::Interactive
                        } else {
                            BudgetClass::Prefetch
                        },
                    },
                )
                .await;
                // A surface that the first budget did not finish keeps being built in the
                // background, each pass picking up where the last stopped (deep trees, F-7).
                let mut carry = first.as_ref().ok().cloned();
                let mut again = carry
                    .as_ref()
                    .is_some_and(|m| m.completeness == Completeness::Truncated(TruncWhy::Deadline));
                send(ReviewMsg::Built {
                    build: b.build,
                    result: first,
                });
                let mut passes = 0;
                while again && b.interactive && passes < BUILD_CONTINUATIONS {
                    passes += 1;
                    let before = io.mirror.stats().live;
                    let next = build::build_model(
                        &io,
                        BuildSpec {
                            surface: b.surface,
                            dirty: Some(Arc::from([])),
                            prev: carry.clone(),
                            budget: BUILD_MORE,
                            class: BudgetClass::Prefetch,
                        },
                    )
                    .await;
                    carry = next.as_ref().ok().cloned();
                    again = carry.as_ref().is_some_and(|m| {
                        m.completeness == Completeness::Truncated(TruncWhy::Deadline)
                            && io.mirror.stats().live > before
                    });
                    send(ReviewMsg::Built {
                        build: b.build,
                        result: next,
                    });
                }
            });
        }
        ReaderEffect::ReviewRevalidate {
            model, probe, clip, ..
        } => {
            set.spawn(async move {
                let verdict = match io {
                    Some(io) => build::revalidate(&io, probe, clip).await,
                    None => RrVerdict::Failed,
                };
                send(ReviewMsg::Revalidated { model, verdict });
            });
        }
        ReaderEffect::ReviewStatusBar { req, root } => {
            set.spawn(async move {
                let result = match io {
                    Some(io) => build::find_status_bar(&io, root).await,
                    None => Err(NavFetchError::Refused),
                };
                send(ReviewMsg::StatusBarFound { req, result });
            });
        }
        ReaderEffect::ReviewAct { req, act } => {
            set.spawn(async move {
                let result = match io {
                    Some(io) => build::act(&io, act).await,
                    None => Err(NavFetchError::Refused),
                };
                send(ReviewMsg::ActionDone { req, result });
            });
        }
        ReaderEffect::PointerAt(req) => {
            // Locate in the app (Interactive budget), then one call to the pointer sink (150 ms); the answer is
            // a message, never a wait on the key path (EX-1).
            let sink = shared.pointer.clone();
            let control = shared.senders.control.clone();
            set.spawn(async move {
                use gorca_output_api::{PointerAvail, PointerError};
                let result = async {
                    let io = io.ok_or(PointerError::NoLocation)?;
                    // Item clicks: the application's own action first (Orca's order); no pointer is needed for it.
                    if let Some(item) = req.item {
                        let action = match item {
                            crate::ItemAction::Click => {
                                gorca_connector_api::ActionReq::Click { node: req.node }
                            }
                            crate::ItemAction::ContextMenu => {
                                gorca_connector_api::ActionReq::ContextMenu { node: req.node }
                            }
                        };
                        if build::try_item_action(&io, action).await? {
                            return Ok(crate::PointerDone::Acted);
                        }
                    }
                    let sink = sink.ok_or(PointerError::Unavailable(PointerAvail::Absent))?;
                    let stale = |at: Option<Instant>| at.is_some_and(|t| Instant::now() > t);
                    if stale(req.not_after) {
                        return Err(PointerError::Stale);
                    }
                    // An item outside the window has no location: scroll it into view once and look again.
                    let strict = req.fallback;
                    let aim = gorca_connector_api::LocateAim::from(req.aim);
                    let target = match build::locate(&io, req.node, req.offset, strict, aim).await {
                        Err(PointerError::NoLocation) if req.item.is_some() || req.fallback => {
                            let scroll =
                                gorca_connector_api::ActionReq::ScrollTo { node: req.node };
                            if build::try_item_action(&io, scroll).await? {
                                tokio::time::sleep(Duration::from_millis(60)).await;
                                build::locate(&io, req.node, req.offset, strict, aim).await?
                            } else {
                                return Err(PointerError::NoLocation);
                            }
                        }
                        other => other?,
                    };
                    // The fallback aims where the page is NOW and where it stays: the node is located
                    // a second time after the scroll and any re-render settled, and the click goes
                    // only if the point did not move (and the Enter is still current).
                    let target = if req.fallback {
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        let again = build::locate(&io, req.node, req.offset, strict, aim).await?;
                        if !same_point(&target, &again) || stale(req.not_after) {
                            return Err(PointerError::Stale);
                        }
                        again
                    } else {
                        target
                    };
                    // NVDA puts the mouse back after its click; so does the fallback.
                    let before = if req.fallback {
                        let d = gorca_rt::Deadline(Instant::now() + POINTER_CALL);
                        sink.position(d).await.ok()
                    } else {
                        None
                    };
                    let d = gorca_rt::Deadline(Instant::now() + POINTER_CALL);
                    let mut opts = gorca_output_api::ClickOpts {
                        if_covered: req.if_covered,
                        ..gorca_output_api::ClickOpts::default()
                    };
                    if matches!(req.act, crate::AtAct::DoubleClick(_)) {
                        opts.count = gorca_output_api::ClickCount::Two;
                    }
                    let done = match req.act {
                        crate::AtAct::Move | crate::AtAct::Hover => {
                            sink.move_to(target, opts, d).await
                        }
                        crate::AtAct::Click(b) | crate::AtAct::DoubleClick(b) => {
                            sink.click_at(target, b, opts, d).await
                        }
                    };
                    if let (Some(p), Ok(_)) = (before, &done) {
                        let d = gorca_rt::Deadline(Instant::now() + POINTER_CALL);
                        let back = gorca_output_api::ClickOpts {
                            if_covered: gorca_output_api::IfCovered::Proceed,
                            ..gorca_output_api::ClickOpts::default()
                        };
                        let _ = sink
                            .move_to(
                                gorca_output_api::PointTarget::Stage { x: p.x, y: p.y },
                                back,
                                d,
                            )
                            .await;
                    }
                    done.map(crate::PointerDone::Outcome)
                }
                .await;
                let _ = control
                    .send(crate::ControlMsg::PointerReply(crate::PointerReply {
                        id: req.id,
                        result,
                    }))
                    .await;
            });
        }
        ReaderEffect::Speak(_)
        | ReaderEffect::PreviewVoice { .. }
        | ReaderEffect::Cue(_)
        | ReaderEffect::Fetch { .. }
        | ReaderEffect::Demand { .. }
        | ReaderEffect::FocusSettled { .. }
        | ReaderEffect::QueryActiveWindowFocus
        | ReaderEffect::ArmTimer(_)
        | ReaderEffect::SetGrabSet(_)
        | ReaderEffect::Pointer(_)
        | ReaderEffect::SpeechCtl(_)
        | ReaderEffect::TextFetch { .. }
        | ReaderEffect::SayAllChunk { .. }
        | ReaderEffect::Config(_)
        | ReaderEffect::Daemon(_)
        | ReaderEffect::Desktop(_)
        | ReaderEffect::Clipboard(_)
        | ReaderEffect::Web(_)
        | ReaderEffect::Braille(_) => {}
    }
}

/// Two located points are the same place (the fallback's stability check).
fn same_point(a: &gorca_output_api::PointTarget, b: &gorca_output_api::PointTarget) -> bool {
    use gorca_output_api::PointTarget::{Stage, Window};
    match (a, b) {
        (Window { x: ax, y: ay, .. }, Window { x: bx, y: by, .. })
        | (Stage { x: ax, y: ay }, Stage { x: bx, y: by }) => {
            (ax - bx).abs() < 1.5 && (ay - by).abs() < 1.5
        }
        (Window { .. }, Stage { .. }) | (Stage { .. }, Window { .. }) => false,
    }
}

/// Most text fetches in flight at once: a Reader that asks more than this is being driven
/// faster than any application answers.
const TEXT_TASKS_MAX: usize = 16;

/// The app side of one text fetch (ADR-0007 TW-5): a task bounded by the request deadline of
/// `class` whose outcome goes to the Reader as a `TextMsg::Fetched`. An app that is gone, hung
/// or refusing answers at once, so the Reader degrades instead of waiting (I-4).
fn spawn_text(
    set: &mut JoinSet<()>,
    shared: &Arc<Shared>,
    req: crate::text::TextReqId,
    op: crate::text::TextOp,
    class: BudgetClass,
    epoch: Epoch,
) {
    use crate::text::caret::Reply;
    use crate::text::{TextMsg, TextOp};
    use gorca_connector_api::ActionReq;
    use gorca_model::TextQuery;
    let tx = shared.senders.text_io.clone();
    let send = move |result: Result<Reply, BackendError>| {
        if tx
            .try_send(TextMsg::Fetched { req, epoch, result })
            .is_err()
        {
            tracing::warn!("reader text queue full; dropped a fetch result");
        }
    };
    let handle = shared.apps.get(op.node().app);
    let (Some(h), true) = (handle, set.len() < TEXT_TASKS_MAX) else {
        send(Err(BackendError::Busy));
        return;
    };
    if !h.admits.load(Ordering::Acquire) {
        bump(&shared.stats.fetch_refused);
        send(Err(BackendError::Busy));
        return;
    }
    let clock = shared.clock.clone();
    let next_req = Arc::clone(&shared.next_req);
    let backend = match op {
        TextOp::Window {
            node,
            around,
            radius,
        } => BackendOp::Text(TextQuery::Window {
            node,
            around,
            radius,
        }),
        TextOp::AtOffset { node, offset, unit } => {
            BackendOp::Text(TextQuery::AtOffset { node, offset, unit })
        }
        TextOp::Selections { node } => BackendOp::Text(TextQuery::Selections { node }),
        TextOp::Format { node, offset } => BackendOp::Text(TextQuery::Format { node, offset }),
        TextOp::Screen { node } => BackendOp::Text(TextQuery::Screen { node }),
        TextOp::SetCaret { node, offset } => {
            BackendOp::Action(ActionReq::SetCaret { node, offset })
        }
    };
    set.spawn(async move {
        let deadline = Deadline::for_class(&clock, class);
        let id = ReqId(next_req.fetch_add(1, Ordering::Relaxed));
        let r = request(&h.requests, id, class, backend, deadline).await;
        match &r {
            Ok(_) => {
                let _ = h.health.try_send(HealthMsg::Success);
            }
            Err(BackendError::Timeout) => {
                let _ = h.health.try_send(HealthMsg::Timeout { class });
            }
            Err(
                BackendError::Gone
                | BackendError::NotSupported
                | BackendError::Busy
                | BackendError::Protocol(_)
                | BackendError::Unresolved,
            ) => {}
        }
        send(r.and_then(|reply| match reply {
            BackendReply::Window(w) => Ok(Reply::Window(w)),
            BackendReply::Unit(u) => Ok(Reply::Unit(u)),
            BackendReply::Selections(s) => Ok(Reply::Selections(s)),
            BackendReply::Format(f) => Ok(Reply::Format(f)),
            BackendReply::ActionDone => Ok(Reply::Done),
            BackendReply::Node(_)
            | BackendReply::Children(_)
            | BackendReply::Subtree(_)
            | BackendReply::Text(_)
            | BackendReply::CaretOffset(_)
            | BackendReply::TextAttributes(_)
            | BackendReply::Hit(_)
            | BackendReply::Matches(_)
            | BackendReply::Target(_)
            | BackendReply::Lines(_) => {
                Err(BackendError::Protocol("unexpected reply kind".to_owned()))
            }
        }));
    });
}

fn action_node(a: &gorca_connector_api::ActionReq) -> NodeKey {
    use gorca_connector_api::ActionReq;
    match a {
        ActionReq::DoDefault { node }
        | ActionReq::Focus { node }
        | ActionReq::SetCaret { node, .. }
        | ActionReq::Select { node }
        | ActionReq::ScrollTo { node }
        | ActionReq::Click { node }
        | ActionReq::ContextMenu { node }
        | ActionReq::SetValue { node, .. } => *node,
    }
}

/// Most deadlines the Reader loop keeps armed at once.
const MAX_TIMERS: usize = 256;

async fn sleep_until(at: Option<Instant>) {
    if let Some(at) = at {
        tokio::time::sleep(at.saturating_duration_since(Instant::now())).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn run_returns_when_shutdown_is_cancelled() {
        let core = Core::new(CoreConfig::default());
        let token = CancellationToken::new();
        let h = tokio::spawn(core.run(token.clone()));
        tokio::task::yield_now().await;
        assert!(!h.is_finished());
        token.cancel();
        assert_eq!(h.await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn run_returns_immediately_if_already_cancelled() {
        let token = CancellationToken::new();
        token.cancel();
        assert_eq!(Core::new(CoreConfig::default()).run(token).await, Ok(()));
    }

    #[test]
    fn core_exposes_shared_state() {
        let core = Core::new(CoreConfig::default());
        assert_eq!(core.epoch().current(), gorca_model::Epoch(0));
        assert!(core.mirrors().is_empty());
        assert_eq!(core.slot_budget().limit(), GLOBAL_SLOT_BUDGET);
        assert_eq!(core.stats().snapshot(), CoreStatsSnapshot::default());
    }

    struct HangingClipboard;

    impl crate::ClipboardSink for HangingClipboard {
        fn set_text(
            &self,
            _req: u64,
            _text: crate::ClipText,
            _deadline: gorca_rt::Deadline,
        ) -> gorca_rt::BoxFuture<'static, Result<(), crate::ClipError>> {
            Box::pin(std::future::pending())
        }

        fn get_text(
            &self,
            _req: u64,
            _deadline: gorca_rt::Deadline,
        ) -> gorca_rt::BoxFuture<'static, Result<crate::ClipText, crate::ClipError>> {
            Box::pin(std::future::pending())
        }
    }

    struct WatchClipboard {
        started: Arc<AtomicBool>,
        dropped: Arc<AtomicBool>,
    }

    impl crate::ClipboardSink for WatchClipboard {
        fn set_text(
            &self,
            _req: u64,
            _text: crate::ClipText,
            _deadline: gorca_rt::Deadline,
        ) -> gorca_rt::BoxFuture<'static, Result<(), crate::ClipError>> {
            Box::pin(async { Err(crate::ClipError::Unavailable) })
        }

        fn get_text(
            &self,
            _req: u64,
            _deadline: gorca_rt::Deadline,
        ) -> gorca_rt::BoxFuture<'static, Result<crate::ClipText, crate::ClipError>> {
            Box::pin(async { Err(crate::ClipError::Unavailable) })
        }

        fn watch_owner(
            &self,
            _notify: Arc<dyn Fn() + Send + Sync>,
        ) -> gorca_rt::BoxFuture<'static, ()> {
            self.started.store(true, Ordering::SeqCst);
            let dropped = Arc::clone(&self.dropped);
            Box::pin(async move {
                struct OnDrop(Arc<AtomicBool>);
                impl Drop for OnDrop {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                let _guard = OnDrop(dropped);
                std::future::pending::<()>().await;
            })
        }
    }

    #[tokio::test]
    async fn the_clipboard_owner_watch_is_owned_by_the_reader_loop_and_cancelled_with_it() {
        let started = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        let sink = Arc::new(WatchClipboard {
            started: Arc::clone(&started),
            dropped: Arc::clone(&dropped),
        });
        let core = Core::new(CoreConfig::default()).with_clipboard_sink(sink);
        let token = CancellationToken::new();
        let h = tokio::spawn(core.run(token.clone()));
        tokio::time::timeout(Duration::from_secs(1), async {
            while !started.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the owner watch starts with the reader loop");
        token.cancel();
        h.await
            .expect("the task joins")
            .expect("the loop stops cleanly");
        assert!(
            dropped.load(Ordering::SeqCst),
            "the watch future is cancelled"
        );
    }

    #[tokio::test]
    async fn a_hanging_clipboard_sink_is_abandoned_at_the_deadline_and_answers_timeout() {
        let mut core =
            Core::new(CoreConfig::default()).with_clipboard_sink(Arc::new(HangingClipboard));
        let shared = Arc::clone(&core.shared);
        let mut tasks: JoinSet<()> = JoinSet::new();
        let deadline = gorca_rt::Deadline(Instant::now() + Duration::from_millis(30));
        spawn_clipboard(
            &mut tasks,
            &shared,
            crate::clipboard::ClipboardEffect::Get { req: 42, deadline },
        );
        let msg = tokio::time::timeout(Duration::from_secs(1), core.inbox.next())
            .await
            .expect("an answer arrives")
            .expect("the inbox stays open");
        let ReaderMsg::Background(crate::reader::BackgroundMsg::Clipboard(
            crate::clipboard::ClipboardMsg::Done { req, result },
        )) = msg
        else {
            panic!("unexpected reader message: {msg:?}");
        };
        assert_eq!(req, 42);
        assert!(matches!(result, Err(crate::ClipError::Timeout)));
        tokio::time::timeout(Duration::from_secs(1), tasks.join_next())
            .await
            .expect("the task ends after the deadline")
            .expect("the task is owned")
            .expect("the task did not panic");
    }

    #[tokio::test]
    async fn slow_desktop_reads_can_never_use_up_the_review_slots() {
        let mut desktop: JoinSet<()> = JoinSet::new();
        let review: JoinSet<()> = JoinSet::new();
        while desktop_has_room(&desktop) {
            desktop.spawn(std::future::pending());
        }
        assert_eq!(desktop.len(), DESKTOP_TASKS_MAX);
        assert!(!desktop_has_room(&desktop), "the desktop reads are bounded");
        assert!(
            review_has_room(&review),
            "and review navigation still has all its slots"
        );
        desktop.abort_all();
    }
    fn sem_rec(
        role: gorca_model::sem::SemRole,
        flags: gorca_model::sem::SemFlags,
    ) -> gorca_model::NodeSem {
        let mut known = gorca_model::sem::GroupMask::EMPTY;
        known.set(gorca_model::sem::Group::Role, true);
        known.set(gorca_model::sem::Group::Flags, true);
        gorca_model::NodeSem {
            rec: Some(Arc::new(gorca_model::sem::SrcRecord {
                sem: gorca_model::sem::Semantics {
                    role,
                    flags,
                    ..Default::default()
                },
                known,
                ..Default::default()
            })),
            entry: None,
        }
    }

    fn snap_with(
        app: AppId,
        id: u64,
        parent: Option<u64>,
        children: &[u64],
        sem: gorca_model::NodeSem,
        name: &str,
    ) -> Arc<NodeSnapshot> {
        let key = NodeKey {
            app,
            local: gorca_model::LocalId(id),
        };
        let parent = parent.map(|p| NodeKey {
            app,
            local: gorca_model::LocalId(p),
        });
        let kids: gorca_model::ChildList = gorca_model::ChildList::Known(
            children
                .iter()
                .map(|c| NodeKey {
                    app,
                    local: gorca_model::LocalId(*c),
                })
                .collect(),
        );
        Arc::new(
            NodeSnapshot::new(key, gorca_model::Freshness::Fresh { at: Instant::now() })
                .with_name(Some(Arc::from(name)))
                .with_parent(parent)
                .with_children(kids)
                .with_sem(sem),
        )
    }

    #[test]
    fn x6_structural_fallback_matches_shell_shapes_without_a_prior_secret_mark() {
        use gorca_model::sem::{SemFlags, SemRole};
        let app = AppId {
            connector: ConnectorId(1),
            serial: 7,
        };
        let (mut writer, read) = gorca_mirror::mirror();
        let snaps = vec![
            snap_with(
                app,
                1,
                None,
                &[2],
                sem_rec(SemRole::Window, SemFlags::empty()),
                "Main stage",
            ),
            snap_with(
                app,
                2,
                Some(1),
                &[3, 4, 5],
                sem_rec(SemRole::Window, SemFlags::empty()),
                "Unlock",
            ),
            snap_with(
                app,
                3,
                Some(2),
                &[],
                sem_rec(SemRole::StaticText, SemFlags::empty()),
                "Click or press a key to unlock",
            ),
            snap_with(
                app,
                4,
                Some(2),
                &[],
                sem_rec(SemRole::PasswordBox, SemFlags::empty()),
                "Password",
            ),
            snap_with(
                app,
                5,
                Some(2),
                &[],
                sem_rec(SemRole::StaticText, SemFlags::empty()),
                "Authentication error",
            ),
        ];
        writer.apply(
            gorca_model::SnapshotBatch::new(snaps.clone()),
            gorca_mirror::ApplyOrigin::Push,
        );
        let dir = MirrorDirectory::new();
        dir.insert(app, &read);
        let key = |id| NodeKey {
            app,
            local: gorca_model::LocalId(id),
        };
        let shell_child = snaps[4].clone();
        assert!(
            x6_ancestor_is_secret(&dir, &shell_child, true),
            "verified Shell lock prompt must be recognised structurally"
        );
        assert!(
            !x6_ancestor_is_secret(&dir, &shell_child, false),
            "without the verified Shell flag the nested window is not a prompt root"
        );
        // A child of the nested lock window inherits the root; the outer Shell window itself
        // is not a prompt root.
        assert!(
            x6_ancestor_is_secret(&dir, &snaps[2], true),
            "a static child of the nested lock window is inside the prompt subtree"
        );
        assert!(
            !mirror_is_prompt_root(&dir, key(1), true),
            "the outermost Shell window is never a prompt root"
        );
        // A modal dialog in any app is a root.
        let (mut writer2, read2) = gorca_mirror::mirror();
        let modal = vec![
            snap_with(
                app,
                10,
                None,
                &[11],
                sem_rec(SemRole::Dialog, SemFlags::MODAL),
                "Unlock",
            ),
            snap_with(
                app,
                11,
                Some(10),
                &[],
                sem_rec(SemRole::PasswordBox, SemFlags::empty()),
                "Password",
            ),
            snap_with(
                app,
                12,
                None,
                &[],
                sem_rec(SemRole::StaticText, SemFlags::empty()),
                "outside",
            ),
        ];
        writer2.apply(
            gorca_model::SnapshotBatch::new(modal.clone()),
            gorca_mirror::ApplyOrigin::Push,
        );
        let dir2 = MirrorDirectory::new();
        dir2.insert(app, &read2);
        assert!(
            mirror_is_prompt_root(&dir2, key(10), false),
            "a modal dialog containing a password is a root in any application"
        );
        assert!(
            !x6_ancestor_is_secret(&dir2, &modal[2], true),
            "a sibling outside the modal dialog is not secret"
        );
    }
    #[test]
    fn x10_private_window_secret_marks_stay_local_and_do_not_over_secret_a_normal_window() {
        use gorca_model::sem::{SemFlags, SemRole};
        let app = AppId {
            connector: ConnectorId(1),
            serial: 13,
        };
        let (mut writer, read) = gorca_mirror::mirror();
        let snaps = vec![
            snap_with(
                app,
                1,
                None,
                &[2, 3],
                sem_rec(SemRole::Window, SemFlags::empty()),
                "Normal",
            ),
            snap_with(
                app,
                2,
                Some(1),
                &[],
                sem_rec(SemRole::Button, SemFlags::empty()),
                "Normal chrome",
            ),
            snap_with(
                app,
                3,
                Some(1),
                &[4],
                sem_rec(SemRole::Window, SemFlags::SECRET),
                "Private Window",
            ),
            snap_with(
                app,
                4,
                Some(3),
                &[],
                sem_rec(SemRole::Button, SemFlags::SECRET),
                "Private chrome",
            ),
        ];
        writer.apply(
            gorca_model::SnapshotBatch::new(snaps.clone()),
            gorca_mirror::ApplyOrigin::Push,
        );
        let dir = MirrorDirectory::new();
        dir.insert(app, &read);
        let key = |id| NodeKey {
            app,
            local: gorca_model::LocalId(id),
        };
        let roots = [key(3)];
        let normal = snaps[1].clone();
        let private = snaps[3].clone();
        assert!(!x6_ancestor_is_secret_with_roots(
            &dir, &normal, false, &roots
        ));
        assert!(x6_ancestor_is_secret_with_roots(
            &dir, &private, false, &roots
        ));
        assert!(snapshot_chain_in_private_roots(
            &dir,
            key(4),
            &private,
            &roots
        ));
        assert!(snapshot_chain_in_private_roots(
            &dir,
            key(3),
            &snaps[2],
            &roots
        ));
        assert!(!snapshot_chain_in_private_roots(
            &dir,
            key(2),
            &normal,
            &roots
        ));
        // Without the roots, the private window's secret marks look application-wide in the
        // incomplete-ancestry fallback (the reason X-10 passes them to exclude the window).
        assert!(mirror_has_prompt_root(&dir, app, false, &mut X6Scan::new()));
        let mut scan = X6Scan::new();
        scan.private_roots.extend_from_slice(&roots);
        assert!(
            !mirror_has_prompt_root(&dir, app, false, &mut scan),
            "a private window's secret marks must not secret a normal window through the X-6 gap fallback"
        );
    }

    /// B20-M2 regression (reviewer probe P2): a direct fetch of a node whose mirror ancestry is
    /// incomplete in an application with a private window root must fail closed secret.
    #[test]
    fn x10_direct_fetch_under_private_window_with_missing_ancestor_fails_closed() {
        use gorca_model::sem::{SemFlags, SemRole};
        let app = AppId {
            connector: ConnectorId(1),
            serial: 14,
        };
        let (mut writer, read) = gorca_mirror::mirror();
        let snaps = vec![
            snap_with(
                app,
                1,
                None,
                &[3, 9],
                sem_rec(SemRole::Application, SemFlags::empty()),
                "Browser",
            ),
            snap_with(
                app,
                3,
                Some(1),
                &[4],
                sem_rec(SemRole::Window, SemFlags::SECRET),
                "Private Window",
            ),
            snap_with(
                app,
                4,
                Some(3),
                &[],
                sem_rec(SemRole::Button, SemFlags::SECRET),
                "Private chrome",
            ),
            // Fetched node 7 has snapshot parent P = 5, which is absent from the mirror.
            snap_with(
                app,
                7,
                Some(5),
                &[],
                sem_rec(SemRole::StaticText, SemFlags::empty()),
                "secret url",
            ),
            snap_with(
                app,
                9,
                Some(1),
                &[],
                sem_rec(SemRole::StaticText, SemFlags::empty()),
                "normal window text",
            ),
        ];
        writer.apply(
            gorca_model::SnapshotBatch::new(snaps.clone()),
            gorca_mirror::ApplyOrigin::Push,
        );
        let dir = MirrorDirectory::new();
        dir.insert(app, &read);
        let key = |id| NodeKey {
            app,
            local: gorca_model::LocalId(id),
        };
        let roots = [key(3)];
        let fetched = snaps[3].clone();
        assert!(!snapshot_sticky_secret(&fetched));
        assert!(
            snapshot_chain_in_private_roots(&dir, key(7), &fetched, &roots),
            "missing mirror ancestor fails closed when the app has a private window"
        );
        assert!(
            in_private_roots(&dir, key(7), &roots),
            "a deep node whose ancestry hits a missing parent is treated as possibly private"
        );
        // Without a private window the same incomplete chain proves nothing.
        assert!(!snapshot_chain_in_private_roots(
            &dir,
            key(7),
            &fetched,
            &[]
        ));
        // A complete chain that reaches the application root without a private window stays
        // visible (no over-secreting the normal window of the same browser process).
        let normal = snaps[4].clone();
        assert!(!snapshot_chain_in_private_roots(
            &dir,
            key(9),
            &normal,
            &roots
        ));
        assert!(!in_private_roots(&dir, key(9), &roots));
    }

    #[test]
    fn x6_gap_fallback_fails_closed_when_the_live_scan_is_truncated() {
        use gorca_model::sem::{SemFlags, SemRole};
        let app = AppId {
            connector: ConnectorId(1),
            serial: 9,
        };
        let (mut writer, read) = gorca_mirror::mirror();
        let snaps = vec![
            snap_with(
                app,
                1,
                None,
                &[],
                sem_rec(SemRole::StaticText, SemFlags::empty()),
                "ordinary-1",
            ),
            snap_with(
                app,
                2,
                None,
                &[],
                sem_rec(SemRole::StaticText, SemFlags::empty()),
                "ordinary-2",
            ),
            snap_with(
                app,
                3,
                None,
                &[],
                sem_rec(SemRole::StaticText, SemFlags::empty()),
                "ordinary-3",
            ),
            snap_with(
                app,
                4,
                None,
                &[5],
                sem_rec(SemRole::Dialog, SemFlags::MODAL),
                "Unlock",
            ),
            snap_with(
                app,
                5,
                Some(4),
                &[],
                sem_rec(SemRole::PasswordBox, SemFlags::empty()),
                "Password",
            ),
        ];
        writer.apply(
            gorca_model::SnapshotBatch::new(snaps),
            gorca_mirror::ApplyOrigin::Push,
        );
        let dir = MirrorDirectory::new();
        dir.insert(app, &read);
        assert!(
            mirror_has_prompt_root(&dir, app, false, &mut X6Scan::new()),
            "the modal prompt root is found with a full budget"
        );
        let mut order = Vec::new();
        let (_, truncated) = read.any_live_checked(usize::MAX, |k, _| {
            order.push(k.local.0);
            false
        });
        assert!(!truncated);
        let modal_pos = order
            .iter()
            .position(|id| *id == 4)
            .expect("the modal root is live");
        let mut scan = X6Scan::new();
        scan.budget = modal_pos;
        assert!(
            mirror_has_prompt_root(&dir, app, false, &mut scan),
            "a truncated live scan must fail closed"
        );
        assert!(scan.exhausted, "truncation is reported as exhausted");

        // An ordinary application with more live nodes than the remaining budget also fails
        // closed: absence of a prompt root is not provable after truncation.
        let app2 = AppId {
            connector: ConnectorId(1),
            serial: 10,
        };
        let (mut writer2, read2) = gorca_mirror::mirror();
        let ordinary: Vec<_> = (1..=4)
            .map(|id| {
                snap_with(
                    app2,
                    id,
                    None,
                    &[],
                    sem_rec(SemRole::StaticText, SemFlags::empty()),
                    "ordinary",
                )
            })
            .collect();
        writer2.apply(
            gorca_model::SnapshotBatch::new(ordinary),
            gorca_mirror::ApplyOrigin::Push,
        );
        let dir2 = MirrorDirectory::new();
        dir2.insert(app2, &read2);
        let mut truncated_scan = X6Scan::new();
        truncated_scan.budget = 2;
        assert!(mirror_has_prompt_root(
            &dir2,
            app2,
            false,
            &mut truncated_scan
        ));
        assert!(truncated_scan.exhausted);
        assert!(
            !mirror_has_prompt_root(&dir2, app2, false, &mut X6Scan::new()),
            "a complete ordinary scan proves there is no prompt root"
        );
    }

    #[test]
    fn x6_gap_fallback_ignores_an_ordinary_password_field() {
        use gorca_model::sem::{SemFlags, SemRole};
        let app = AppId {
            connector: ConnectorId(1),
            serial: 11,
        };
        let (mut writer, read) = gorca_mirror::mirror();
        let password = Arc::new(
            (*snap_with(
                app,
                2,
                Some(1),
                &[],
                sem_rec(SemRole::PasswordBox, SemFlags::empty()),
                "Password",
            ))
            .clone()
            .with_source(
                gorca_model::Role::PasswordEntry,
                gorca_model::StateSet::empty(),
            ),
        );
        assert!(
            snapshot_sticky_secret(&password),
            "a native password field stays a native secret"
        );
        assert!(
            !snapshot_app_secret_mark(&password),
            "a native password is not an application-wide X-5/X-6 mark"
        );
        writer.apply(
            gorca_model::SnapshotBatch::new(vec![
                snap_with(
                    app,
                    1,
                    None,
                    &[2, 3],
                    sem_rec(SemRole::Window, SemFlags::empty()),
                    "Main",
                ),
                password,
                snap_with(
                    app,
                    3,
                    Some(1),
                    &[],
                    sem_rec(SemRole::StaticText, SemFlags::empty()),
                    "ordinary",
                ),
            ]),
            gorca_mirror::ApplyOrigin::Push,
        );
        let dir = MirrorDirectory::new();
        dir.insert(app, &read);
        assert!(
            !mirror_has_prompt_root(&dir, app, false, &mut X6Scan::new()),
            "an ordinary password field elsewhere in the app is not a prompt proof"
        );

        // The structural check still finds a modal dialog that contains a native password.
        let (mut writer2, read2) = gorca_mirror::mirror();
        let pw = Arc::new(
            (*snap_with(
                app,
                11,
                Some(10),
                &[],
                sem_rec(SemRole::PasswordBox, SemFlags::empty()),
                "Password",
            ))
            .clone()
            .with_source(
                gorca_model::Role::PasswordEntry,
                gorca_model::StateSet::empty(),
            ),
        );
        writer2.apply(
            gorca_model::SnapshotBatch::new(vec![
                snap_with(
                    app,
                    10,
                    None,
                    &[11],
                    sem_rec(SemRole::Dialog, SemFlags::MODAL),
                    "Unlock",
                ),
                pw,
            ]),
            gorca_mirror::ApplyOrigin::Push,
        );
        let dir2 = MirrorDirectory::new();
        dir2.insert(app, &read2);
        assert!(mirror_has_prompt_root(
            &dir2,
            app,
            false,
            &mut X6Scan::new()
        ));
    }

    #[test]
    fn x6_gap_fallback_fails_closed_at_the_candidate_cap() {
        use gorca_model::sem::{SemFlags, SemRole};
        let app = AppId {
            connector: ConnectorId(1),
            serial: 12,
        };
        let (mut writer, read) = gorca_mirror::mirror();
        let dialogs: Vec<_> = (1..=u64::try_from(MAX_X6_GAP_CANDIDATES).unwrap_or(128) + 2)
            .map(|id| {
                snap_with(
                    app,
                    id,
                    None,
                    &[],
                    sem_rec(SemRole::Dialog, SemFlags::MODAL),
                    "dialog",
                )
            })
            .collect();
        writer.apply(
            gorca_model::SnapshotBatch::new(dialogs),
            gorca_mirror::ApplyOrigin::Push,
        );
        let dir = MirrorDirectory::new();
        dir.insert(app, &read);
        let mut scan = X6Scan::new();
        assert!(
            mirror_has_prompt_root(&dir, app, false, &mut scan),
            "more candidates than the cap must fail closed"
        );
        assert!(scan.exhausted, "the candidate cap is reported as exhausted");
    }

    #[test]
    fn fetch_identity_placeholders_include_empty_and_unknown_identities() {
        for info in [
            test_app_info("", ""),
            test_app_info(":1.42", ""),
            test_app_info("", "gtk"),
            test_app_info("Files", "unknown"),
            test_app_info(":1.42", "gtk"),
        ] {
            assert!(info_is_placeholder(&info), "{info:?}");
        }
        assert!(!info_is_placeholder(&test_app_info("Files", "gtk")));
    }

    fn test_app_info(name: &str, toolkit: &str) -> gorca_model::AppInfo {
        gorca_model::AppInfo {
            toolkit: Arc::from(toolkit),
            app_name: Arc::from(name),
            pid: None,
            connector_kind: gorca_model::ConnectorKind::Fake,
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

    #[test]
    fn fetch_identity_never_pairs_resolved_with_a_placeholder() {
        let placeholder = test_app_info(":1.55", "unknown");
        let real = test_app_info("Files", "gtk");
        for _ in 0..200 {
            let info = Arc::new(arc_swap::ArcSwap::from_pointee(placeholder.clone()));
            let resolved = Arc::new(AtomicBool::new(false));
            let (w_info, w_resolved) = (Arc::clone(&info), Arc::clone(&resolved));
            let real = real.clone();
            let writer = std::thread::spawn(move || {
                std::thread::yield_now();
                w_info.store(Arc::new(real));
                w_resolved.store(true, Ordering::Release);
            });
            loop {
                let (got, is_resolved) = load_fetch_identity(&info, &resolved);
                assert!(
                    !is_resolved || !info_is_placeholder(&got),
                    "resolved flag paired with placeholder identity"
                );
                if is_resolved {
                    break;
                }
                std::thread::yield_now();
            }
            writer.join().unwrap();
        }
    }

    mod hit_review_tests {
        use super::*;
        use std::collections::HashMap;
        use std::sync::PoisonError;

        use gorca_connector_api::{BackendOp, BackendReply, BackendRequest};
        use gorca_model::{ChildList, LocalId, NodeSnapshot, Point, PropMask, Role, StateSet};
        use gorca_output_api::{
            Button, ButtonAct, ClickOpts, PointTarget, PointerAvail, PointerError, PointerOutcome,
            PointerPos, PointerSink, PointerWindow, ToplevelHint, WindowInfo,
        };
        use gorca_rt::BoxFuture;

        fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
            m.lock().unwrap_or_else(PoisonError::into_inner)
        }

        #[derive(Default)]
        struct BackendCfg {
            hints: HashMap<NodeKey, ToplevelHint>,
            hits: HashMap<NodeKey, Option<NodeKey>>,
            locate_delay: Duration,
            hit_hang: bool,
            locate_calls: Vec<NodeKey>,
            hit_calls: Vec<(NodeKey, Point)>,
            locate_deadlines: Vec<Duration>,
            hit_deadlines: Vec<Duration>,
            parked: Vec<BackendRequest>,
        }

        async fn serve_backend(
            mut rx: gorca_rt::mpsc::Receiver<BackendRequest>,
            cfg: Arc<std::sync::Mutex<BackendCfg>>,
        ) {
            while let Some(req) = rx.recv().await {
                match req.op {
                    BackendOp::Locate { node, .. } => {
                        let (delay, hint) = {
                            let mut c = lock(&cfg);
                            c.locate_calls.push(node);
                            c.locate_deadlines
                                .push(req.deadline.remaining(Instant::now()));
                            (c.locate_delay, c.hints.get(&node).cloned())
                        };
                        if !delay.is_zero() {
                            tokio::time::sleep(delay).await;
                        }
                        let r = match hint {
                            Some(top) => Ok(BackendReply::Target(PointTarget::Window {
                                top,
                                x: 0.0,
                                y: 0.0,
                            })),
                            None => Err(BackendError::Gone),
                        };
                        let _ = req.reply.send(r);
                    }
                    BackendOp::HitTest { root, point } => {
                        let hang = {
                            let mut c = lock(&cfg);
                            c.hit_calls.push((root, point));
                            c.hit_deadlines.push(req.deadline.remaining(Instant::now()));
                            c.hit_hang
                        };
                        if hang {
                            lock(&cfg).parked.push(req);
                            continue;
                        }
                        let hit = lock(&cfg).hits.get(&root).copied().flatten();
                        let _ = req.reply.send(Ok(BackendReply::Hit(hit)));
                    }
                    BackendOp::Fetch { .. }
                    | BackendOp::Children { .. }
                    | BackendOp::Subtree { .. }
                    | BackendOp::ChildSnapshots { .. }
                    | BackendOp::Siblings { .. }
                    | BackendOp::Ancestry { .. }
                    | BackendOp::CacheDump { .. }
                    | BackendOp::Text(_)
                    | BackendOp::Action(_)
                    | BackendOp::Collection(_)
                    | BackendOp::Probe => {
                        let _ = req.reply.send(Err(BackendError::NotSupported));
                    }
                }
            }
        }

        struct TestSink {
            avail: gorca_rt::watch::Sender<PointerAvail>,
            answer: std::sync::Mutex<Option<Result<PointerWindow, PointerError>>>,
            delay: std::sync::Mutex<Duration>,
            deadline_seen: std::sync::Mutex<Option<Duration>>,
        }

        impl TestSink {
            fn new() -> Arc<Self> {
                let (avail, _) = gorca_rt::watch::channel(PointerAvail::Ready { version: 2 });
                Arc::new(Self {
                    avail,
                    answer: std::sync::Mutex::new(None),
                    delay: std::sync::Mutex::new(Duration::ZERO),
                    deadline_seen: std::sync::Mutex::new(None),
                })
            }
        }

        impl PointerSink for TestSink {
            fn click_at(
                &self,
                _t: PointTarget,
                _b: Button,
                _o: ClickOpts,
                _d: Deadline,
            ) -> BoxFuture<'_, Result<PointerOutcome, PointerError>> {
                Box::pin(async { Err(PointerError::NoLocation) })
            }
            fn move_to(
                &self,
                _t: PointTarget,
                _o: ClickOpts,
                _d: Deadline,
            ) -> BoxFuture<'_, Result<PointerOutcome, PointerError>> {
                Box::pin(async { Err(PointerError::NoLocation) })
            }
            fn button(
                &self,
                _b: Button,
                _a: ButtonAct,
                _d: Deadline,
            ) -> BoxFuture<'_, Result<PointerOutcome, PointerError>> {
                Box::pin(async { Err(PointerError::NoLocation) })
            }
            fn release_all(&self, _d: Deadline) -> BoxFuture<'_, Result<u32, PointerError>> {
                Box::pin(async { Ok(0) })
            }
            fn position(&self, _d: Deadline) -> BoxFuture<'_, Result<PointerPos, PointerError>> {
                Box::pin(async { Err(PointerError::NoLocation) })
            }
            fn pointer_window(
                &self,
                d: Deadline,
            ) -> BoxFuture<'_, Result<PointerWindow, PointerError>> {
                let delay = *lock(&self.delay);
                Box::pin(async move {
                    *lock(&self.deadline_seen) = Some(d.remaining(Instant::now()));
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let a = lock(&self.answer).clone();
                    match a {
                        Some(r) => r,
                        None => Err(PointerError::NoLocation),
                    }
                })
            }
            fn availability(&self) -> gorca_rt::watch::Receiver<PointerAvail> {
                self.avail.subscribe()
            }
        }

        struct HitRig {
            shared: Arc<Shared>,
            cfg: Arc<std::sync::Mutex<BackendCfg>>,
            sink: Arc<TestSink>,
            root: NodeKey,
            windows: Vec<NodeKey>,
        }

        fn snap(
            key: NodeKey,
            role: Role,
            name: &str,
            parent: Option<NodeKey>,
            children: &[NodeKey],
        ) -> Arc<NodeSnapshot> {
            Arc::new(
                NodeSnapshot::new(key, gorca_model::Freshness::Fresh { at: Instant::now() })
                    .with_name(Some(Arc::from(name)))
                    .with_parent(parent)
                    .with_children(ChildList::Known(children.iter().copied().collect()))
                    .with_have(PropMask::PRESENT | PropMask::PARENT | PropMask::CHILDREN)
                    .with_test_source(role, StateSet::SHOWING | StateSet::VISIBLE),
            )
        }

        fn hit_rig(pid: u32, shell: bool, titles: &[&str]) -> HitRig {
            let core = Core::new(CoreConfig::default());
            let shared = Arc::clone(&core.shared);
            drop(core);
            let app = AppId {
                connector: ConnectorId(1),
                serial: pid.max(1),
            };
            let key = |local: u64| NodeKey {
                app,
                local: LocalId(local),
            };
            let root = key(1);
            let windows: Vec<NodeKey> = (0..titles.len())
                .map(|i| key(2 + u64::try_from(i).unwrap_or(0)))
                .collect();
            let mut nodes = vec![snap(root, Role::Application, "App", None, &windows)];
            for (win, title) in windows.iter().zip(titles.iter()) {
                nodes.push(snap(*win, Role::Window, title, Some(root), &[]));
            }
            let (mut writer, handle) = gorca_mirror::mirror();
            writer.apply(
                gorca_model::SnapshotBatch {
                    nodes,
                    ..Default::default()
                },
                gorca_mirror::ApplyOrigin::Push,
            );
            shared.mirrors.insert(app, &handle);
            shared.mirrors.set_pid(app, Some(pid));
            shared.mirrors.set_root(app, Some(root));
            let (req_tx, req_rx) = gorca_rt::mpsc::channel(32);
            let (health_tx, _health_rx) = gorca_rt::mpsc::channel(8);
            let (fill_tx, _fill_rx) = gorca_rt::mpsc::channel(8);
            let info = Arc::new(ArcSwap::from_pointee(gorca_model::AppInfo {
                toolkit: Arc::from("gtk"),
                app_name: Arc::from("App"),
                pid: Some(pid),
                connector_kind: gorca_model::ConnectorKind::Fake,
                verified_shell: shell,
                dump_complete: false,
                exe: None,
                evidence: Box::default(),
                same_uid: true,
                text_unit: gorca_model::TextUnit::Scalar,
                text_insert_slack: 0,
                edit_quirks: gorca_model::EditQuirks::default(),
                page_events_settle_ms: 0,
                web_engine: gorca_model::WebEngine::None,
                root: Some(root),
                sem_tables: None,
            }));
            shared.apps.insert(
                app,
                &AppHandle {
                    requests: req_tx,
                    health: health_tx,
                    admits: Arc::new(AtomicBool::new(true)),
                    fill: fill_tx,
                    sensitive: Arc::new(AtomicBool::new(false)),
                    info,
                    identity_resolved: Arc::new(AtomicBool::new(true)),
                    private_windows: Arc::new(std::sync::Mutex::new(
                        std::collections::HashSet::new(),
                    )),
                },
            );
            let cfg = Arc::new(std::sync::Mutex::new(BackendCfg::default()));
            tokio::spawn(serve_backend(req_rx, Arc::clone(&cfg)));
            HitRig {
                shared,
                cfg,
                sink: TestSink::new(),
                root,
                windows,
            }
        }

        fn hint(pid: u32, title: &str, origin: (i32, i32), active: bool) -> ToplevelHint {
            ToplevelHint {
                pid,
                title: Arc::from(title),
                atspi_origin: origin,
                atspi_size: (500, 400),
                child_space: gorca_output_api::ChildSpace::Toplevel,
                pid_is_proxy: false,
                active,
            }
        }

        fn window_row(id: u64, pid: u32, title: &str, focused: bool, visible: bool) -> WindowInfo {
            WindowInfo {
                id,
                pid,
                title: Arc::from(title),
                wayland: true,
                frame: (0, 0, 500, 400),
                buffer: (0, 0, 500, 400),
                monitor: 0,
                focused,
                minimized: false,
                visible,
                scale: 1.0,
                x_scale: 1.0,
            }
        }

        fn pointer_at(wx: f64, wy: f64, window: u64) -> PointerPos {
            PointerPos {
                x: 100.0 + wx,
                y: 200.0 + wy,
                window,
                wx,
                wy,
                monitor: 0,
            }
        }

        #[tokio::test]
        async fn hit_review_wm3_picks_the_active_same_title_surface_and_hit_tests_once() {
            let rig = hit_rig(100, false, &["Terminal", "Terminal"]);
            let (w1, w2) = (rig.windows[0], rig.windows[1]);
            *lock(&rig.sink.answer) = Some(Ok(PointerWindow {
                pos: pointer_at(10.0, 20.0, 7),
                window: Some(window_row(7, 100, "Terminal", true, true)),
            }));
            {
                let mut c = lock(&rig.cfg);
                c.hints.insert(w1, hint(100, "Terminal", (0, 0), true));
                c.hints.insert(w2, hint(100, "Terminal", (700, 0), false));
                c.hits.insert(w1, Some(w1));
                c.hits.insert(w2, Some(w2));
            }
            let hit = hit_review(rig.sink.as_ref(), &rig.shared)
                .await
                .expect("hit review");
            let hit = hit.expect("the active candidate is selected");
            assert_eq!((hit.surface, hit.hit, hit.stage), (w1, w1, false));
            assert_eq!(hit.point, (10.0, 20.0));
            {
                let c = lock(&rig.cfg);
                assert_eq!(
                    c.hit_calls,
                    vec![(w1, Point { x: 10, y: 20 })],
                    "only the selected surface is hit-tested"
                );
                assert!(
                    lock(&rig.sink.deadline_seen).is_some_and(|d| d <= Duration::from_millis(150)),
                    "pointer_window gets the 150 ms sub-deadline"
                );
                assert!(
                    c.hit_deadlines
                        .iter()
                        .all(|d| *d <= Duration::from_millis(250)),
                    "hit test gets the 250 ms sub-deadline"
                );
                assert!(
                    c.locate_deadlines
                        .iter()
                        .all(|d| *d <= Duration::from_millis(120)),
                    "locate gets an Interactive deadline"
                );
            }
            // The focused window flag matters only when the pointer window is focused.
            *lock(&rig.sink.answer) = Some(Ok(PointerWindow {
                pos: pointer_at(10.0, 20.0, 7),
                window: Some(window_row(7, 100, "Terminal", false, true)),
            }));
            let hit = hit_review(rig.sink.as_ref(), &rig.shared)
                .await
                .expect("hit review");
            assert!(hit.is_none(), "unfocused tie is refused");
        }

        #[tokio::test]
        async fn hit_review_refuses_ambiguous_and_title_mismatched_fallthrough() {
            // Same title, two active hints at different AT-SPI origins: still ambiguous.
            let rig = hit_rig(101, false, &["Terminal", "Terminal", "Other"]);
            let (w1, w2, w3) = (rig.windows[0], rig.windows[1], rig.windows[2]);
            *lock(&rig.sink.answer) = Some(Ok(PointerWindow {
                pos: pointer_at(10.0, 20.0, 7),
                window: Some(window_row(7, 101, "Terminal", true, true)),
            }));
            {
                let mut c = lock(&rig.cfg);
                c.hints.insert(w1, hint(101, "Terminal", (0, 0), true));
                c.hints.insert(w2, hint(101, "Terminal", (600, 0), true));
                c.hints.insert(w3, hint(101, "Other", (0, 0), true));
            }
            let hit = hit_review(rig.sink.as_ref(), &rig.shared)
                .await
                .expect("hit review");
            assert!(hit.is_none(), "two active same-title origins are ambiguous");
            assert!(
                lock(&rig.cfg).hit_calls.is_empty(),
                "no hit test on ambiguity"
            );

            // Exact title wins; a miss on the selected surface never falls through to another.
            {
                let mut c = lock(&rig.cfg);
                c.hints.clear();
                c.hits.clear();
                c.hints.insert(w1, hint(101, "Terminal", (0, 0), false));
                c.hints.insert(w2, hint(101, "Other", (0, 0), true));
                c.hints.insert(w3, hint(101, "Third", (0, 0), false));
                c.hits.insert(w1, None);
                c.hits.insert(w2, Some(w2));
            }
            let hit = hit_review(rig.sink.as_ref(), &rig.shared)
                .await
                .expect("hit review");
            assert!(hit.is_none(), "miss on the selected title surface is final");
            let c = lock(&rig.cfg);
            assert_eq!(
                c.hit_calls.len(),
                1,
                "never tries the other windows: {:?}",
                c.hit_calls
            );
            assert_eq!(c.hit_calls[0].0, w1);
        }

        #[tokio::test]
        async fn hit_review_shell_window_zero_uses_stage_and_verified_shell_root() {
            let rig = hit_rig(102, true, &["Shell window"]);
            *lock(&rig.sink.answer) = Some(Ok(PointerWindow {
                pos: PointerPos {
                    x: 321.0,
                    y: 234.0,
                    wx: 321.0,
                    wy: 234.0,
                    window: 0,
                    monitor: 0,
                },
                window: None,
            }));
            lock(&rig.cfg).hits.insert(rig.root, Some(rig.root));
            let hit = hit_review(rig.sink.as_ref(), &rig.shared)
                .await
                .expect("hit review")
                .expect("shell hit");
            assert_eq!(hit.surface, rig.root);
            assert_eq!(hit.hit, rig.root);
            assert!(hit.stage);
            assert_eq!(hit.point, (321.0, 234.0));
            let c = lock(&rig.cfg);
            assert_eq!(c.hit_calls, vec![(rig.root, Point { x: 321, y: 234 })]);
            assert!(
                c.locate_calls.is_empty(),
                "stage coordinates need no locate"
            );
        }

        #[tokio::test]
        async fn hit_review_hidden_window_is_not_visible_and_asks_nothing() {
            let rig = hit_rig(103, false, &["Terminal"]);
            let w1 = rig.windows[0];
            *lock(&rig.sink.answer) = Some(Ok(PointerWindow {
                pos: pointer_at(10.0, 20.0, 7),
                window: Some(window_row(7, 103, "Terminal", true, false)),
            }));
            lock(&rig.cfg)
                .hints
                .insert(w1, hint(103, "Terminal", (0, 0), true));
            let r = hit_review(rig.sink.as_ref(), &rig.shared).await;
            assert!(matches!(r, Err(PointerError::NotVisible)));
            let c = lock(&rig.cfg);
            assert!(c.locate_calls.is_empty() && c.hit_calls.is_empty());
        }

        #[tokio::test]
        async fn hit_review_whole_command_stops_at_the_500ms_budget() {
            let rig = hit_rig(104, false, &["T1", "T2", "T3"]);
            *lock(&rig.sink.answer) = Some(Ok(PointerWindow {
                pos: pointer_at(10.0, 20.0, 7),
                window: Some(window_row(7, 104, "T3", true, true)),
            }));
            *lock(&rig.sink.delay) = Duration::from_millis(130);
            {
                let mut c = lock(&rig.cfg);
                c.locate_delay = Duration::from_millis(90);
                c.hit_hang = true;
                for (win, title) in rig.windows.iter().zip(["T1", "T2", "T3"]) {
                    c.hints.insert(*win, hint(104, title, (0, 0), true));
                    c.hits.insert(*win, Some(*win));
                }
            }
            let t0 = Instant::now();
            let r = hit_review(rig.sink.as_ref(), &rig.shared)
                .await
                .expect("hit review");
            let elapsed = t0.elapsed();
            assert!(r.is_none());
            let c = lock(&rig.cfg);
            assert_eq!(c.hit_calls.len(), 1, "the selected surface is hit-tested");
            // Without the 500 ms total budget the hung hit test would wait its own 250 ms
            // deadline after ~130 + 3*90 = 400 ms (about 650 ms).
            assert!(
                elapsed < Duration::from_millis(620),
                "total budget cut the command at ~500 ms, took {elapsed:?}"
            );
            assert!(
                elapsed >= Duration::from_millis(350),
                "the slow locate/pointer work happened, took {elapsed:?}"
            );
            let _ = rig.root;
        }

        fn key_shard(key: NodeKey) -> u64 {
            use std::hash::BuildHasher;
            let h = BuildHasher::hash_one(&gorca_mirror::KeyBuild, key);
            let mut x = h.wrapping_add(0x9E37_79B9_7F4A_7C15);
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((x ^ (x >> 31)) >> 58) % 64
        }

        /// R10-S4: a window listed by the desktop but outside the 4096-node live scan must be
        /// merged into the pointer surface candidates even when the scan found another surface.
        #[test]
        fn pointer_surfaces_merges_a_listed_window_beyond_the_live_scan_cap() {
            let core = Core::new(CoreConfig::default());
            let shared = Arc::clone(&core.shared);
            drop(core);
            let app = AppId {
                connector: ConnectorId(1),
                serial: 91,
            };
            let key = |local: u64| NodeKey {
                app,
                local: LocalId(local),
            };
            // The mirror scans shards 0..63 in order and stops after POINTER_LIVE_SCAN live
            // entries: put the target window in the last shard and fit all fillers before it.
            let find_key = |from: u64, pred: &dyn Fn(u64) -> bool| {
                (from..from.saturating_add(100_000))
                    .find(|id| pred(*id))
                    .expect("key with the wanted shard")
            };
            let early_local = find_key(2, &|id| key_shard(key(id)) == 0);
            let target_local = find_key(early_local + 1, &|id| key_shard(key(id)) == 63);
            let root_local = find_key(target_local + 1, &|id| key_shard(key(id)) < 63);
            let (root, early, target) = (key(root_local), key(early_local), key(target_local));
            let mut nodes = Vec::with_capacity(4_104);
            nodes.push(snap(root, Role::Application, "App", None, &[early, target]));
            nodes.push(snap(early, Role::Window, "Early", Some(root), &[]));
            nodes.push(snap(target, Role::Window, "Target", Some(root), &[]));
            let mut id = root_local + 1;
            while nodes.len() < 4_104 {
                let k = key(id);
                if k != root && k != early && k != target && key_shard(k) < 63 {
                    nodes.push(snap(k, Role::Label, "filler", None, &[]));
                }
                id += 1;
            }
            let (mut writer, handle) = gorca_mirror::mirror();
            writer.apply(
                gorca_model::SnapshotBatch {
                    nodes,
                    ..Default::default()
                },
                gorca_mirror::ApplyOrigin::Push,
            );
            shared.mirrors.insert(app, &handle);
            shared.mirrors.set_root(app, Some(root));
            let out = pointer_surfaces(&shared, &[app]);
            assert!(
                out.contains(&early),
                "the scanned surface is present: {out:?}"
            );
            assert!(
                out.contains(&target),
                "listed window beyond the 4096-node live scan is merged: {out:?}"
            );
            assert_eq!(
                out.iter().position(|k| *k == early),
                Some(0),
                "scanned surfaces keep priority over the listing: {out:?}"
            );
            assert_eq!(
                out.iter().filter(|k| **k == early).count(),
                1,
                "deduplicated: {out:?}"
            );
            assert_eq!(out.iter().filter(|k| **k == target).count(), 1);
        }
    }
}

#[cfg(test)]
mod source_arbitration_tests {
    use super::*;
    use gorca_connector_api::{
        AppIdentity, ConnectorCaps, ProcessIdentity as ApiProcessIdentity, RefusalReason,
    };
    use gorca_model::{EditQuirks, TextUnit, WebEngine};

    fn app_info(kind: ConnectorKind, web: WebEngine) -> gorca_model::AppInfo {
        gorca_model::AppInfo {
            toolkit: Arc::from("gtk4"),
            app_name: Arc::from("demo"),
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

    fn verified(pid: u32, start: u64, caps: ConnectorCaps) -> AppIdentity {
        AppIdentity {
            process: Some(ApiProcessIdentity { pid, start }),
            caps,
        }
    }

    fn deadline() -> Deadline {
        Deadline::after(&Clock::System, Duration::from_secs(1))
    }

    async fn wait_until(mut cond: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !cond() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("condition within deadline");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn preferred_source_preempts_one_owner_and_dedupes_the_other() {
        let mut core = Core::new(CoreConfig {
            source_preference: SourcePreference::AccessKit,
            ..CoreConfig::default()
        });
        let reg_atspi = core.connector_registrar(ConnectorId(1));
        let reg_ak = core.connector_registrar(ConnectorId(2));
        let mirrors = core.mirrors();
        let stats = core.stats();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(core.run(shutdown.clone()));

        let old = reg_atspi
            .announce(
                gorca_connector_api::ScopeKey(Arc::from(":1.7")),
                app_info(ConnectorKind::Atspi, WebEngine::None),
                verified(4242, 99, ConnectorCaps::PRIVATE_WINDOW_DETECTION),
                deadline(),
            )
            .await
            .expect("AT-SPI owns the unclaimed app first");
        wait_until(|| mirrors.connector_kind(old.app) == Some(ConnectorKind::Atspi)).await;

        let new = reg_ak
            .announce(
                gorca_connector_api::ScopeKey(Arc::from("accesskit:1")),
                app_info(ConnectorKind::AccessKit, WebEngine::None),
                verified(4242, 99, ConnectorCaps::empty()),
                deadline(),
            )
            .await
            .expect("preferred AccessKit preempts AT-SPI");
        assert_ne!(new.app, old.app);
        wait_until(|| {
            mirrors.connector_kind(old.app).is_none()
                && mirrors.connector_kind(new.app) == Some(ConnectorKind::AccessKit)
                && mirrors.len() == 1
        })
        .await;
        assert_eq!(
            reg_atspi
                .announce(
                    gorca_connector_api::ScopeKey(Arc::from(":1.7")),
                    app_info(ConnectorKind::Atspi, WebEngine::None),
                    verified(4242, 99, ConnectorCaps::PRIVATE_WINDOW_DETECTION),
                    deadline(),
                )
                .await
                .unwrap_err(),
            RegistrarError::Deduplicated {
                preferred: ConnectorKind::AccessKit
            }
        );
        let s = stats.snapshot();
        assert_eq!(s.sources_preempted, 1);
        assert_eq!(s.sources_announced_atspi, 1);
        assert_eq!(s.sources_announced_accesskit, 1);
        assert_eq!(s.sources_deduped_atspi, 1);
        // S-1: the preempted actor was retired and awaited before the new owner's announce
        // returned; its old port cannot recreate directory/mirror state afterwards.
        assert!(mirrors.connector_kind(old.app).is_none());
        assert_eq!(mirrors.len(), 1);
        let mut late_info = app_info(ConnectorKind::Atspi, WebEngine::None);
        late_info.app_name = Arc::from("late-old");
        assert!(
            old.lifecycle(gorca_model::AppLifecycle::Appeared(late_info))
                .is_err(),
            "the retired actor's control lane is closed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(mirrors.connector_kind(old.app).is_none());
        assert_eq!(mirrors.len(), 1);
        shutdown.cancel();
        let _ = task.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn default_preference_dedupes_accesskit_and_policy_refusals_fail_closed() {
        let mut core = Core::new(CoreConfig::default());
        let reg_atspi = core.connector_registrar(ConnectorId(1));
        let reg_ak = core.connector_registrar(ConnectorId(2));
        let mirrors = core.mirrors();
        let stats = core.stats();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(core.run(shutdown.clone()));

        // Unverified AccessKit is refused under the default AT-SPI preference.
        assert_eq!(
            reg_ak
                .announce(
                    gorca_connector_api::ScopeKey(Arc::from("accesskit:1")),
                    app_info(ConnectorKind::AccessKit, WebEngine::None),
                    AppIdentity::default(),
                    deadline(),
                )
                .await
                .unwrap_err(),
            RegistrarError::Refused {
                reason: RefusalReason::UnverifiedNonPreferred
            }
        );
        // AccessKit does not declare private-window detection: a web app is refused.
        assert_eq!(
            reg_ak
                .announce(
                    gorca_connector_api::ScopeKey(Arc::from("accesskit:2")),
                    app_info(ConnectorKind::AccessKit, WebEngine::Gecko),
                    verified(77, 2, ConnectorCaps::empty()),
                    deadline(),
                )
                .await
                .unwrap_err(),
            RegistrarError::Refused {
                reason: RefusalReason::WebAppWithoutPrivateDetection
            }
        );
        // AT-SPI owns the verified app; AccessKit is deduplicated (no second actor).
        let atspi = reg_atspi
            .announce(
                gorca_connector_api::ScopeKey(Arc::from(":1.9")),
                app_info(ConnectorKind::Atspi, WebEngine::Gecko),
                verified(1001, 5, ConnectorCaps::PRIVATE_WINDOW_DETECTION),
                deadline(),
            )
            .await
            .unwrap();
        wait_until(|| mirrors.connector_kind(atspi.app) == Some(ConnectorKind::Atspi)).await;
        assert_eq!(
            reg_ak
                .announce(
                    gorca_connector_api::ScopeKey(Arc::from("accesskit:3")),
                    app_info(ConnectorKind::AccessKit, WebEngine::None),
                    verified(1001, 5, ConnectorCaps::empty()),
                    deadline(),
                )
                .await
                .unwrap_err(),
            RegistrarError::Deduplicated {
                preferred: ConnectorKind::Atspi
            }
        );
        assert_eq!(mirrors.len(), 1);
        let s = stats.snapshot();
        assert_eq!(s.sources_unverified_refused, 1);
        assert_eq!(s.sources_web_refused, 1);
        assert_eq!(s.sources_deduped_accesskit, 1);

        // Once the owner retires, the retry succeeds.
        reg_atspi.retire(atspi.app).unwrap();
        wait_until(|| mirrors.is_empty()).await;
        let ak = reg_ak
            .announce(
                gorca_connector_api::ScopeKey(Arc::from("accesskit:3")),
                app_info(ConnectorKind::AccessKit, WebEngine::None),
                verified(1001, 5, ConnectorCaps::empty()),
                deadline(),
            )
            .await
            .expect("retry after owner retirement");
        wait_until(|| mirrors.connector_kind(ak.app) == Some(ConnectorKind::AccessKit)).await;
        shutdown.cancel();
        let _ = task.await;
    }
}
