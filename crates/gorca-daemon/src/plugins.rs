// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin runtime as the core's fusion writers see it (ADR-0026 M18a): loads the packages,
//! matches them to scopes and runs their `derive` on plugin actors behind the core's
//! [`PluginService`] / [`ScopeRunner`] traits. The only place that joins `gorca-core` and
//! `gorca-plugin-host`.
//!
//! * Packages come from the first-party directory (tier T2 if pinned, otherwise refused) and
//!   `$XDG_DATA_HOME/gorca/plugins` (third party, untrusted until the user marks it).
//! * A scope gets one actor per matching plugin. Every plugin has a writer-owned [`Slot`]
//!   (strikes, backoff, disable) whose events are the replies of the actor.
//! * A busy plugin is never skipped: its newest job is sent anyway and displaces the queued one
//!   (the displaced job's nodes are re-queued by the core), so one slow plugin cannot starve.
//! * An unverified application identity gets first-party, non-URL-scoped plugins only.
//! * Scheduling of the interactive handoff is the statistical scheduler SPS (ADR-0026 section
//!   2.4.7, crate `gorca-plugin-sched`) or, behind `[plugins] scheduler = "labels"`, the fixed
//!   interim policy. Under SPS the key-down hub ([`Prewake`]) pre-wakes a few plugin workers per
//!   key under a CPU token bucket, every focus change gets a plan (placement, fuel share, hold
//!   per plugin) and the writer waits for each waited plugin up to its own hold, never past the
//!   absolute clamp `t0 + D - fuse reserve`.

mod reload;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

use gorca_core::plugin_port::{
    Dirty, ExtentEffect, FactEffect, FactValue, Governor, GroupEffect, Handoff, HideEffect, Job,
    PluginMeta, PluginService, PluginTier, Reply, ReplyBody, Row, ScopeRunner, ScopeSpec,
    VActionDecl, VActionEffect, VActionOn as CoreVActionOn, VGroupDecl, VGroupOn as CoreVGroupOn,
    default_fact_sources,
};
use gorca_core::{
    AnchorKinds, FactSourceSpec, GrantPolicy, InputNeeds, SourceDescriptor, extension_identity,
};
use gorca_model::sem::SourceClass;
use gorca_plugin_host::actor::{ActorRunner, Config as ActorConfig};
use gorca_plugin_host::call::{
    DeriveJob, Exec, PlannedJob, PluginExec, PluginReply, ReplySink, ReplyTiming, Turn, WLaneRunner,
};
use gorca_plugin_host::fact_grant::{effective_fact_grant, fact_tier};
use gorca_plugin_host::host::{Effect, Target, Value};
use gorca_plugin_host::instance::{Compiler, DirtyNode, EngineOptions, Loaded};
use gorca_plugin_host::layout::PackageDigest;
use gorca_plugin_host::limits::{B1_BACKGROUND, B2_INTERACTIVE, FuelGrant, KAPPA_PROVISIONAL};
use gorca_plugin_host::local::{Activation, Inputs, LocalState};
pub use gorca_plugin_host::package::parse_pins;
use gorca_plugin_host::package::{
    Manifest, Package, Pin, Priority, Source, Watch, World, load_dir_traced_scoped,
};
use gorca_plugin_host::slot::{Action, Event, JobId, Slot, SlotState};
use gorca_plugin_host::sysscope::{
    Classification, IdEvidence, SYSTEM_SCOPES_ID, ScopeKey, SystemScopes, classify, classify_app,
    load_system_scopes,
};
use gorca_plugin_host::trust::{Perms, SystemScope, TrustTier};
use gorca_plugin_host::trust_store::{TrustFile, TrustRecord, Unusable};
use gorca_plugin_host::urlmatch::{UrlPattern, host_of, origin_of};
use gorca_plugin_host::view::{ModelView, ScopeInfo};
use gorca_plugin_sched::{
    Assignment, KeyClass, Label, Observation, Params as SchedParams, PlaceMode, Scheduler,
    SpinBucket, Start, Tier, Triggered, TurnTimes,
};

/// The bounded wait window `D` (ADR-0026 r4).
const D_WINDOW: Duration = Duration::from_micros(300);

/// How long a key-down keeps the idle plugin workers spinning under the `labels` policy: the
/// focus change that follows a key arrives within a few milliseconds, and a running worker
/// answers it without a wake-up.
const PREWAKE_SPIN: Duration = Duration::from_millis(8);
/// Under `labels`, pre-wakes at most this often (a typist's repeat rate must not keep every core
/// hot).
const PREWAKE_EVERY_NS: u64 = 20_000_000;
/// Reserved inside `D` for fusing after the wait, on top of admitting the replies (ADR section
/// 2.4.7.3: default 8 us).
const FUSE_RESERVE: Duration = Duration::from_micros(24);
/// Prior for the cost unit of admitting replies after the wait, until a turn has measured it.
/// Admitting `n` replies costs about `unit * (n + 1)`: a fixed part about as large as one reply
/// (measured: 1 reply 12 us, 10 replies 60-90 us).
const ADMIT_UNIT_PRIOR_NS: u64 = 5_000;
/// The cost unit never exceeds this, whatever the recent peak says.
const UNIT_CAP_NS: u64 = 12_000;

/// CPU placement of the interactive plugin path (`[plugins] placement`, M18a-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlacementPolicy {
    /// With the `sps` scheduler on a hybrid CPU: the writer's wait and the plugins it waits for on
    /// the P cores (a soft mask), refinement and third-party plugins on the E cores. Elsewhere,
    /// and under `labels`, nothing is pinned.
    #[default]
    Auto,
    /// Leave every thread to the kernel.
    Off,
}

impl PlacementPolicy {
    /// `"auto"` or `"off"`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// How the CPU classes are turned into masks (M18a-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shape {
    workers: WorkerShape,
    writer: WriterShape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriterShape {
    /// The writer thread is never touched: moving a running thread costs a migration, which was
    /// a millisecond-sized tail on about 1 turn in 100 at 200 ms spacing (M18a-5).
    Free,
    /// Moved off the low-power cores for a waited turn.
    Wide,
    /// Moved to the P cores for a waited turn.
    Fast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerShape {
    /// Every waited-for worker on the P cores.
    Strict,
    /// Waited-for workers on P and E cores, never the low-power ones.
    Wide,
    /// As many waited-for workers on the P cores as leave one P core for the writer, the rest wide:
    /// the P cluster is never oversubscribed by spinning workers.
    Capped,
}

impl Default for Shape {
    fn default() -> Self {
        Self::of(5)
    }
}

impl Shape {
    fn of(v: u8) -> Self {
        match v {
            1 => Self {
                workers: WorkerShape::Strict,
                writer: WriterShape::Fast,
            },
            2 => Self {
                workers: WorkerShape::Wide,
                writer: WriterShape::Wide,
            },
            3 => Self {
                workers: WorkerShape::Capped,
                writer: WriterShape::Wide,
            },
            4 => Self {
                workers: WorkerShape::Capped,
                writer: WriterShape::Fast,
            },
            _ => Self {
                workers: WorkerShape::Capped,
                writer: WriterShape::Free,
            },
        }
    }

    /// One mask per plugin id; `background` marks the plugins that never gate a turn.
    fn worker_masks(
        self,
        p: &gorca_rt::topology::Placement,
        background: &[bool],
    ) -> Vec<Option<Vec<usize>>> {
        let mut on_fast = 0usize;
        let room = p.fast.len().saturating_sub(1).max(1);
        background
            .iter()
            .map(|&bg| {
                if bg {
                    return p.bulk.clone();
                }
                match self.workers {
                    WorkerShape::Strict => Some(p.fast.clone()),
                    WorkerShape::Wide => Some(p.wide.clone()),
                    WorkerShape::Capped => {
                        on_fast += 1;
                        Some(if on_fast <= room {
                            p.fast.clone()
                        } else {
                            p.wide.clone()
                        })
                    }
                }
            })
            .collect()
    }

    /// The CPUs a waited writer turn is held on; `None`: the thread is left alone.
    fn writer_mask(self, p: &gorca_rt::topology::Placement) -> Option<Vec<usize>> {
        match self.writer {
            WriterShape::Free => None,
            WriterShape::Wide => Some(p.wide.clone()),
            WriterShape::Fast => Some(p.fast.clone()),
        }
    }
}

/// `[plugins] idle_lease` (DP-1 option (b), owner-approved 2026-10-25).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IdleLeasePolicy {
    /// Hold a `/dev/cpu_dma_latency` lease while plugins are active (a no-op with one info line
    /// when the device is not writable).
    #[default]
    Auto,
    /// Never open the device.
    Off,
}

impl IdleLeasePolicy {
    /// `"auto"` or `"off"`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// The DP-1 lease as an [`IdleStateHook`]: every key-down that arms plugin workers renews it.
#[derive(Debug)]
struct LeaseHook(gorca_rt::pmqos::PmQosLease);

impl IdleStateHook for LeaseHook {
    fn plugins_active(&self, now_ns: u64) {
        self.0.touch(now_ns);
    }
}

/// Which policy schedules the interactive handoff (`[plugins] scheduler`, ADR-0026 section
/// 2.4.7.12, C-4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SchedulerPolicy {
    /// The statistical scheduler. Opt-in: C-4 has not passed on a quiet host yet (see
    /// `docs/reports/m18a-3-sps.md`).
    Sps,
    /// The fixed interim policy: pre-wake every worker on every key (rate-limited), wait for
    /// every non-refinement plugin up to `D`, serial-equivalent fuel shares.
    #[default]
    Labels,
}

impl SchedulerPolicy {
    /// `"sps"` or `"labels"`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sps" => Some(Self::Sps),
            "labels" => Some(Self::Labels),
            _ => None,
        }
    }

    /// The name used in the settings file.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sps => "sps",
            Self::Labels => "labels",
        }
    }
}

/// Hook point for the host idle-state decision DP-1 (ADR-0026 section 2.4.7.10, **pending the
/// owner**). **No implementation ships and nothing is installed**: `Prewake` has no hook unless a
/// caller sets one, so the behaviour is DP-1 option (a), accept the host's idle states.
///
/// If the owner picks option (b), a `/dev/cpu_dma_latency` lease implements this trait: take (or
/// renew) the lease in [`IdleStateHook::plugins_active`], release it 2 s after the last call and
/// force a re-take after 30 s of continuous holding (section 2.4.7.10, "Definition of plugins
/// active"). A failure to open the node must be logged once (`pm-qos-unavailable`, errno) and must
/// not change anything else. No udev rule or other system change belongs in this crate.
pub trait IdleStateHook: Send + Sync + std::fmt::Debug {
    /// Plugins became active: a key-down armed at least one worker. Called from the keyboard
    /// pump, so it must not block (an atomic store and at most one non-blocking syscall).
    fn plugins_active(&self, now_ns: u64);
}

/// The SPS state of one scope: written by the scope's writer (plan, observe) and by the key-down
/// hub (pre-wake). Both hold the lock for microseconds; the hub only `try_lock`s.
#[derive(Debug)]
struct Sps {
    sched: Mutex<Scheduler>,
}

/// One registered scope.
#[derive(Debug)]
struct Hook {
    handle: gorca_plugin_host::actor::PrewakeHandle,
    sps: Option<Arc<Sps>>,
}

/// The key-down hook of the plugin runtime: the keyboard pump calls [`Prewake::key_down_class`]
/// before the key reaches the Reader, so the workers that the focus change will need are already
/// running when the writer turn starts its bounded wait. Never blocks.
///
/// Under SPS each scope's scheduler decides how many workers and which to arm, and all scopes
/// draw on one CPU token bucket (SPS-9: at most 200 ms of burst and 150 ms of spin per second,
/// per process). Under `labels` every worker of every scope is armed, at most once per 20 ms.
#[derive(Debug)]
pub struct Prewake {
    scopes: Mutex<Vec<Hook>>,
    last_ns: std::sync::atomic::AtomicU64,
    bucket: Mutex<SpinBucket>,
    /// Key-downs that found a lock busy and did nothing (diagnostics).
    contended: std::sync::atomic::AtomicU64,
    /// The DP-1 hook point; unset (the default) means no lease and no system change.
    idle_hook: OnceLock<Arc<dyn IdleStateHook>>,
}

impl Default for Prewake {
    fn default() -> Self {
        Self {
            scopes: Mutex::new(Vec::new()),
            last_ns: std::sync::atomic::AtomicU64::new(0),
            bucket: Mutex::new(SpinBucket::standard()),
            contended: std::sync::atomic::AtomicU64::new(0),
            idle_hook: OnceLock::new(),
        }
    }
}

impl Prewake {
    /// Install the DP-1 hook (once; a second call is ignored). Default off: nothing calls this in
    /// the product until the owner decides DP-1.
    pub fn set_idle_hook(&self, hook: Arc<dyn IdleStateHook>) -> bool {
        self.idle_hook.set(hook).is_ok()
    }

    fn register(&self, handle: gorca_plugin_host::actor::PrewakeHandle, sps: Option<Arc<Sps>>) {
        lock(&self.scopes).push(Hook { handle, sps });
    }

    /// A key went down (class unknown: treated as navigation). A contended or recent call does
    /// nothing.
    pub fn key_down(&self) {
        self.key_down_class(KeyClass::Nav);
    }

    /// A key event of the keyboard pump: only presses of keys that can change the focus count;
    /// modifiers alone and releases do nothing.
    pub fn key_event(&self, ev: &gorca_input_api::KeyEvent) {
        if let Some(class) = key_class(ev) {
            self.key_down_class(class);
        }
    }

    /// A key of `class` went down.
    pub fn key_down_class(&self, class: KeyClass) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
        let now = gorca_rt::process::monotonic_ns();
        let Ok(mut hooks) = self.scopes.try_lock() else {
            self.contended.fetch_add(1, Relaxed);
            return;
        };
        // Under `labels` a recent pre-wake is enough; the SPS scopes decide for themselves.
        let last = self.last_ns.load(Acquire);
        let labels_due = now.saturating_sub(last) >= PREWAKE_EVERY_NS
            && self
                .last_ns
                .compare_exchange(last, now, AcqRel, Acquire)
                .is_ok();
        let mut bucket = self.bucket.try_lock().ok();
        let mut armed_any = false;
        hooks.retain(|h| match &h.sps {
            None => {
                armed_any |= labels_due;
                if labels_due {
                    h.handle.arm(PREWAKE_SPIN)
                } else {
                    h.handle.arm_set(0, 0)
                }
            }
            Some(sps) => {
                let (Ok(mut sched), Some(bucket)) = (sps.sched.try_lock(), bucket.as_mut()) else {
                    self.contended.fetch_add(1, Relaxed);
                    return h.handle.arm_set(0, 0);
                };
                let pw = sched.on_key_down(class, now / 1000, bucket);
                armed_any |= pw.threads > 0;
                h.handle
                    .arm_set(u64::from(pw.who), pw.until_us.saturating_mul(1000))
            }
        });
        if armed_any && let Some(hook) = self.idle_hook.get() {
            hook.plugins_active(now);
        }
    }

    /// Key-downs that did nothing because a lock was busy (diagnostics).
    pub fn contended(&self) -> u64 {
        self.contended.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Scopes registered and still alive (tests).
    pub fn len(&self) -> usize {
        lock(&self.scopes).len()
    }

    /// True when no scope is registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The class of a key event for the scheduler, `None` for what cannot change the focus (releases,
/// modifier keys alone).
#[must_use]
pub fn key_class(ev: &gorca_input_api::KeyEvent) -> Option<KeyClass> {
    use gorca_input_api::Modifiers;
    if !ev.pressed {
        return None;
    }
    match ev.keysym {
        // Shift_L .. Hyper_R, Num_Lock, ISO_Level3_Shift: modifiers and locks.
        0xffe1..=0xffee | 0xff7f | 0xfe03 => None,
        0xff09 | 0xfe20 => Some(KeyClass::Tab),
        0xff0d | 0xff8d => Some(KeyClass::Enter),
        0xff50..=0xff57 | 0xff96..=0xff9c => Some(KeyClass::Nav),
        _ => {
            let chord = ev
                .modifiers
                .intersects(Modifiers::CONTROL | Modifiers::MOD1 | Modifiers::MOD4);
            Some(if ev.unichar != 0 && !chord {
                KeyClass::Type
            } else {
                KeyClass::Other
            })
        }
    }
}

/// First-party pins (`# gorca-pins v2`, then `<id> <package digest>` per line), generated by
/// `tools/build-plugins.sh`. The digest covers the manifest, the component and the catalogs.
const PINS_TEXT: &str = include_str!("../../../plugins/pins.txt");

/// The compiled-in first-party pin list (`plugins/pins.txt` at build time). Exposed for the
/// `gorca plugin pins` CLI, which lets installers verify a packed/UPX binary.
#[must_use]
pub fn first_party_pins_text() -> &'static str {
    PINS_TEXT
}

/// The pin list compiled into the daemon.
fn first_party_pins() -> &'static [Pin] {
    static PINS: OnceLock<Vec<Pin>> = OnceLock::new();
    PINS.get_or_init(|| parse_pins(PINS_TEXT))
}

/// Where the runtime looks and what it adds for tests.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginOptions {
    /// `$XDG_DATA_HOME/gorca/plugins`.
    pub user_dir: Option<PathBuf>,
    /// The first-party directory (`/usr/lib/gorca/addons`).
    pub first_party_dir: Option<PathBuf>,
    /// The compiled-component cache directory.
    pub cache_dir: Option<PathBuf>,
    /// `id=pattern` pairs adding a URL pattern (`file://` allowed) to a loaded plugin: the
    /// private-session test knob, never read from a config file.
    pub url_extra: Vec<(String, String)>,
    /// Compile for the portable baseline (`GORCA_CPU_DISABLE=all`).
    pub portable: bool,
    /// `$XDG_CONFIG_HOME/gorca/plugin-trust.toml`: the user's trust record (ADR-0031 §2.3). The
    /// daemon only reads it. `None`: nothing is trusted, so no third-party package runs.
    pub trust_file: Option<PathBuf>,
    /// How long the writer spins in its bounded wait before it parks. `None`: the whole window
    /// (`D`, 0.3 ms): a parked writer wakes late from a deep idle state, a spinning one does not.
    /// Costs at most 0.3 ms of one core per focus change.
    pub writer_spin: Option<Duration>,
    /// Pre-armed workers replay their last interactive job once per arming to warm their caches
    /// (default off: an extra invocation of plugin code, pending the owner).
    pub warm_on_arm: Option<bool>,
    /// `[plugins] scheduler`: the scheduling policy of the interactive handoff.
    pub scheduler: SchedulerPolicy,
    /// `[plugins] placement`: CPU placement of the writer's wait and the plugin workers.
    pub placement: PlacementPolicy,
    /// `[plugins] idle_lease`: hold a `/dev/cpu_dma_latency` lease while plugins are active.
    pub idle_lease: IdleLeasePolicy,
    /// The device node for the lease (`None`: `/dev/cpu_dma_latency`); tests only.
    pub idle_lease_device: Option<PathBuf>,
    /// Benchmark knob, never read from a file: which placement shape `Auto` uses (1 strict,
    /// 2 wide, 3 capped with the writer off the low-power cores, 4 capped with the writer on the P
    /// cores, 5 or unset capped with the writer left alone); `None` is the product default.
    pub placement_variant: Option<u8>,
    /// Most workers SPS pre-wakes per key (`None`: the ADR default of 6). A diagnostic knob of the
    /// benchmarks, never read from a file.
    pub sps_k_max: Option<usize>,
    /// `GORCA_SCHED_LOG`: append the SPS input log of every scope to this file when the scope
    /// closes (numbers only, ADR-0026 SPS-6). Set by `main` from the environment.
    pub sched_log: Option<PathBuf>,
}

struct Entry {
    manifest: Manifest,
    tier: TrustTier,
    grants: Perms,
    loaded: Loaded,
    extra_urls: Vec<UrlPattern>,
    /// The package digest (PD-1) this entry was activated from.
    digest: PackageDigest,
    /// Set when the plugin must stop: untrusted, disabled, changed, removed, quarantined. Scopes
    /// that already run it mask it at their next turn (facts retracted); new scopes skip it.
    stop: Arc<AtomicBool>,
    /// When the plugin was masked in a scope (ADR-0019 §2.5 escalation to `Quarantined`).
    masked_at: Mutex<Vec<Instant>>,
    quarantined: AtomicBool,
    /// The decayed activation ledger shared by every generation of the entry (RS-1).
    activations: Arc<ActivationLedger>,
}

/// RS-1 activation history kept by plugin id for the life of the process: a reload or a new
/// package generation does not reset what the user actually used.
#[derive(Debug, Default)]
struct ActivationLedger {
    counters: Mutex<HashMap<String, gorca_plugin_host::residency::ActivationCounter>>,
}

impl ActivationLedger {
    fn note(&self, id: &str) {
        let mut g = lock(&self.counters);
        g.entry(id.to_owned()).or_default().note(Instant::now());
    }

    fn decayed(&self, id: &str) -> u64 {
        let g = lock(&self.counters);
        g.get(id).map_or(0, |c| c.decayed(Instant::now()))
    }
}

/// Masked in this many scopes within [`QUARANTINE_WINDOW`] is quarantined.
const QUARANTINE_SCOPES: usize = 3;
const QUARANTINE_WINDOW: Duration = Duration::from_secs(600);

impl Entry {
    fn third_party(&self) -> bool {
        self.tier.is_third_party()
    }

    /// The plugin never gates a turn (refinement, or third party): its worker runs on the
    /// efficiency cores under `[plugins] placement = "auto"`.
    fn background(&self) -> bool {
        self.manifest.priority == Priority::Refinement
            || matches!(
                self.tier,
                TrustTier::Untrusted | TrustTier::Dev | TrustTier::TrustedThirdParty
            )
    }

    /// The executor of one actor: the plugin instance, with its message facts resolved on the
    /// worker thread (the writer's admission stays cheap). A third party gets a fresh instance
    /// for every call (ADR-0031 LT-2).
    fn exec(&self) -> Box<dyn Exec> {
        Box::new(ResolvingExec {
            inner: PluginExec::new(
                self.loaded.clone(),
                self.grants,
                self.tier,
                self.manifest.memory_mib,
            )
            .fresh_per_call(self.third_party())
            .with_key_chords(gorca_plugin_host::package::declared_key_chords(
                &self.manifest.key_chords,
            )),
            ns: self.manifest.id.clone(),
        })
    }

    fn url_scoped(&self) -> bool {
        !self.manifest.urls.is_empty() || !self.extra_urls.is_empty()
    }

    fn stopped(&self) -> bool {
        self.stop.load(AtomicOrdering::Relaxed)
    }

    /// A scope masked this plugin (strikes or disable). Three in ten minutes quarantine it.
    fn note_masked(&self) {
        if !self.third_party() {
            return;
        }
        let now = Instant::now();
        let mut g = lock(&self.masked_at);
        g.retain(|t| now.duration_since(*t) < QUARANTINE_WINDOW);
        g.push(now);
        if g.len() >= QUARANTINE_SCOPES {
            self.quarantined.store(true, AtomicOrdering::Relaxed);
            self.stop.store(true, AtomicOrdering::Relaxed);
            tracing::warn!(id = %self.manifest.id, "plugin quarantined");
        }
    }

    fn matches(&self, scope: &ScopeSpec, scopes: Option<&SystemScopes>) -> bool {
        if self.stopped() {
            return false;
        }
        let third = self.third_party();
        // K2 plugins serve one document, K1 plugins one application (first and third party once
        // 12g: an application third party runs only on an Ordinary application scope).
        match (self.manifest.world, scope.doc) {
            (World::Site, true) | (World::AppModule, false) => {}
            (World::Site, false) | (World::AppModule, true) | (World::Data, _) => return false,
        }
        let evidence = daemon_evidence(&scope.evidence);
        let url = scope.url.as_deref();
        let app_ok = self.manifest.apps.is_empty()
            || self.manifest.selectors.iter().any(|sel| {
                evidence.as_ref().is_some_and(|e| e.matches(sel)) || sel.identity() == *scope.app
            });
        let url_ok = !self.url_scoped()
            || url.is_some_and(|u| {
                self.manifest.urls.iter().any(|p| p.matches(u))
                    || self.extra_urls.iter().any(|p| p.matches(u))
            });
        // An unverified identity gets first-party plugins without a URL scope only: the
        // application's name is what it says about itself (ADR-0026 section 2.7). A third-party
        // application scope is judged by the classifier (evidence grade, uid, no terminal).
        let identity_ok = if third && !scope.doc {
            true
        } else {
            scope.verified || (self.tier == TrustTier::FirstParty && !self.url_scoped())
        };
        // Third-party code runs on ordinary scopes only (SY-1): a document with a usable origin,
        // or an application scope the system-scope classifier calls Ordinary (SS-0..SS-4).
        let ordinary = if !third {
            true
        } else if scope.doc {
            classify(&ScopeKey::Document {
                doc: 0,
                generation: scope.generation,
                origin: url.and_then(origin_of).unwrap_or_default(),
            }) == Classification::Ordinary
        } else {
            scopes.is_some_and(|s| {
                classify_app(
                    Some(s),
                    scope.same_uid,
                    evidence.as_ref(),
                    scope.has_terminal,
                ) == Classification::Ordinary
            })
        };
        app_ok && url_ok && identity_ok && ordinary
    }
}

/// Convert the core's evidence into the host's identity class (ADR-0031 §2.11.1).
fn daemon_evidence(e: &gorca_model::IdentityEvidence) -> Option<IdEvidence> {
    match e {
        gorca_model::IdentityEvidence::Unknown => None,
        gorca_model::IdentityEvidence::Exe { name, path } => Some(IdEvidence::Exe {
            name: name.to_string(),
            path: path.to_string(),
        }),
        gorca_model::IdentityEvidence::Snap(n) => Some(IdEvidence::Snap(n.to_string())),
        gorca_model::IdentityEvidence::Flatpak(i) => Some(IdEvidence::Flatpak(i.to_string())),
        gorca_model::IdentityEvidence::Desktop(i) => Some(IdEvidence::Desktop(i.to_string())),
    }
}

/// The identity index keys of an application scope: its legacy identity string and every
/// selector identity its evidence carries (bare name, `exe:`, `snap:`, `flatpak:`, `desktop:`).
fn scope_identity_keys(scope: &ScopeSpec) -> Vec<String> {
    let mut v = vec![scope.app.to_string()];
    if let Some(ev) = daemon_evidence(&scope.evidence) {
        v.extend(ev.identities());
    }
    v
}

/// The loaded entries and the indexes that find the candidates of a scope without looking at
/// every package (ADR-0031 SC-8, AP-7).
struct Registry {
    entries: Vec<Arc<Entry>>,
    /// First-party entries (and any entry the host index cannot place): always candidates.
    plain: Vec<usize>,
    /// Exact host of a third-party site entry to its indices.
    hosts: HashMap<String, Vec<usize>>,
    /// Identity string of a third-party application entry to its indices (built, unused until
    /// application scopes ship).
    idents: HashMap<String, Vec<usize>>,
    wants_url: bool,
}

impl Registry {
    fn new(entries: Vec<Arc<Entry>>) -> Self {
        let mut plain = Vec::new();
        let mut hosts: HashMap<String, Vec<usize>> = HashMap::new();
        let mut idents: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, e) in entries.iter().enumerate() {
            if !e.third_party() {
                plain.push(i);
                continue;
            }
            match e.manifest.world {
                World::Site => {
                    for h in e.manifest.urls.iter().filter_map(UrlPattern::exact_host) {
                        let v = hosts.entry(h.to_owned()).or_default();
                        if !v.contains(&i) {
                            v.push(i);
                        }
                    }
                }
                World::AppModule => {
                    for sel in &e.manifest.selectors {
                        idents.entry(sel.identity()).or_default().push(i);
                    }
                }
                World::Data => {}
            }
        }
        let wants_url = entries.iter().any(|e| e.url_scoped());
        Self {
            entries,
            plain,
            hosts,
            idents,
            wants_url,
        }
    }

    /// The entries that may match `scope`, in registry order.
    fn candidates(&self, scope: &ScopeSpec) -> Vec<&Arc<Entry>> {
        let mut ix: Vec<usize> = self.plain.clone();
        if let Some(h) = scope.url.as_deref().and_then(host_of)
            && let Some(v) = self.hosts.get(&h)
        {
            ix.extend(v);
        }
        if !scope.doc {
            for key in scope_identity_keys(scope) {
                if let Some(v) = self.idents.get(&key) {
                    ix.extend(v);
                }
            }
        }
        ix.sort_unstable();
        ix.dedup();
        ix.into_iter().filter_map(|i| self.entries.get(i)).collect()
    }
}

/// At most this many third-party plugins run in one scope (ADR-0031 SC-7); the rest are over the
/// limit and counted in the log.
pub const MAX_THIRD_PARTY_PER_SCOPE: usize = 8;

/// What the runtime knows about one local package (diagnostics, `explain`, tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalReport {
    /// The directory name, which is the plugin id when the package is valid (PK-1).
    pub id: String,
    /// Its state.
    pub state: LocalState,
}

/// Something the user should hear once (ADR-0031 §2.3.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The trust file is unusable: every third-party package is off. Carries a stable code.
    TrustFileUnusable(&'static str),
    /// A valid local package was found with no usable trust record (`report.addon_found`).
    AddonFound { id: String, name: String },
    /// A trusted package changed since it was trusted and was stopped (`report.addon_changed`).
    AddonChanged { id: String, name: String },
    /// A trusted package does not link against this gorca (`report.addon_incompatible`).
    AddonIncompatible { id: String, name: String },
}

/// The loader of the user's packages and the state it keeps between reloads.
struct LocalLoader {
    user_dir: PathBuf,
    trust_path: Option<PathBuf>,
    compiler: Compiler,
    pins: Vec<Pin>,
    /// The loaded `gorca.system-scopes` data (MV-9); `None`: application plugins stay off.
    scopes: Option<Arc<SystemScopes>>,
    reload_lock: Mutex<()>,
    table: Mutex<LocalTable>,
}

#[derive(Default)]
struct LocalTable {
    reports: Vec<LocalReport>,
    /// Quarantined this session: id to the digest that was quarantined.
    quarantine: BTreeMap<String, PackageDigest>,
    /// The last trust-file state a notice was made for.
    trust_unusable: Option<Unusable>,
    notices: Vec<Notice>,
    /// `(id, kind, digest)` already announced this session (ADR-0031 §2.3.2: once per
    /// (id, digest) per session for found/changed/incompatible).
    notified: BTreeSet<(String, u8, [u8; 32])>,
}

/// Where live add-on notices go (the daemon's control channel).
type NoticeSink = Arc<dyn Fn(Notice) + Send + Sync>;

/// The plugin runtime: the loaded packages and the shared keypress-path governor.
pub struct PluginRuntime {
    registry: RwLock<Arc<Registry>>,
    /// The first-party entries (fixed for the life of the runtime).
    first: Vec<Arc<Entry>>,
    local: Option<LocalLoader>,
    compiler: Option<Compiler>,
    /// The file watcher, while it runs ([`PluginRuntime::start_watch`]).
    watcher: Mutex<Option<gorca_plugin_host::watch::Watcher>>,
    gov: Arc<Governor>,
    prewake: Arc<Prewake>,
    writer_spin: Duration,
    warm_on_arm: bool,
    policy: SchedulerPolicy,
    placement: Option<Arc<gorca_rt::topology::Placement>>,
    placement_shape: Shape,
    sps_k_max: Option<usize>,
    sched_log: Option<PathBuf>,
    /// `report.synthetic_structure` (ADR-0029 §2.7): the user's live view switch.
    synthetic: AtomicBool,
    /// `[plugins] synthetic` build opt-in (ADR-0029 §2.7); the report switch cannot enable
    /// containers without it.
    structure_optin: AtomicBool,
    /// Where live notices go (the daemon's control channel). `None`: kept in `LocalTable` until
    /// [`PluginRuntime::take_notices`] or [`PluginRuntime::set_notice_sink`].
    notice_sink: Mutex<Option<NoticeSink>>,
    /// The loaded `gorca.system-scopes` data (ADR-0031 SY-3); `None` fails closed.
    system_scopes: Option<Arc<SystemScopes>>,
    /// RS-1 activation history, shared across entry reloads.
    activations: Arc<ActivationLedger>,
}

impl std::fmt::Debug for PluginRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginRuntime")
            .field("plugins", &self.ids())
            .finish_non_exhaustive()
    }
}

/// The plugin's message catalogs (`i18n/en.msg`, `i18n/ru.msg`, the format of the core's catalogs)
/// under its id as the namespace: the texts its message facts resolve to. The texts are the
/// verified buffers the package digest covers (ADR-0031 PK-5), never re-read from disk.
fn register_catalogs(id: &str, catalogs: &[(String, String)]) {
    let mut files: Vec<(gorca_i18n::Lang, &str)> = Vec::new();
    for (code, text) in catalogs {
        let lang = match code.as_str() {
            "en" => gorca_i18n::Lang::En,
            "ru" => gorca_i18n::Lang::Ru,
            _ => continue,
        };
        files.push((lang, text.as_str()));
    }
    if files.is_empty() {
        return;
    }
    match gorca_i18n::ext::register_extension(id, &files) {
        Ok(errs) if !errs.is_empty() => {
            tracing::warn!(
                id,
                lines = errs.len(),
                "plugin catalog has lines that do not parse"
            );
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(id, error = %e, "plugin catalog refused"),
    }
}

/// Log a refused package. A first-party refusal names the error (our own manifest). A
/// third-party refusal carries only the id (the directory name, PK-1), the digest prefix and a
/// stable code: the error text can quote manifest lines, hosts and URL patterns (ADR-0031 LG-2).
fn log_refusal(
    dir: &Path,
    source: Source,
    digest: Option<&gorca_plugin_host::layout::PackageDigest>,
    e: &gorca_plugin_host::package::PackageError,
) {
    let id = dir.file_name().and_then(|n| n.to_str()).unwrap_or("?");
    let prefix = digest.map(|d| d.to_hex()[..12].to_owned());
    match source {
        Source::Installed => {
            tracing::warn!(id, digest = ?prefix, error = %e, "plugin package refused");
        }
        Source::User | Source::DevDir => {
            tracing::warn!(id, digest = ?prefix, code = e.code(), "plugin package refused");
        }
    }
}

fn package_dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.join("manifest.toml").is_file())
        .collect();
    v.sort();
    v
}

impl PluginRuntime {
    /// `[plugins] synthetic` (ADR-0029 §2.7): let document scopes build plugin-declared virtual
    /// containers. A Base setting read once at startup.
    pub fn set_synthetic(&self, on: bool) {
        self.synthetic.store(on, AtomicOrdering::Relaxed);
    }

    /// Set the `[plugins] synthetic` build opt-in (the report switch is ANDed with it).
    pub fn set_structure_optin(&self, on: bool) {
        self.structure_optin.store(on, AtomicOrdering::Relaxed);
    }

    /// Deliver notices to `sink` as they happen (the daemon's control channel). Pending notices
    /// (startup) are delivered at once.
    pub fn set_notice_sink(&self, sink: impl Fn(Notice) + Send + Sync + 'static) {
        *lock(&self.notice_sink) = Some(Arc::new(sink));
        let pending = self
            .local
            .as_ref()
            .map(|l| std::mem::take(&mut lock(&l.table).notices))
            .unwrap_or_default();
        if !pending.is_empty() {
            self.emit_notices(pending);
        }
    }

    /// Send notices to the sink when one is set, else keep them for [`take_notices`].
    fn emit_notices(&self, notices: Vec<Notice>) {
        if notices.is_empty() {
            return;
        }
        let sink = lock(&self.notice_sink).clone();
        if let Some(f) = sink {
            for n in notices {
                f(n);
            }
        } else if let Some(l) = &self.local {
            lock(&l.table).notices.extend(notices);
        }
    }

    /// Load every package. Blocking (compiles components on a cache miss): call it off the
    /// async executor. A package that fails to load is logged and skipped; nothing here can
    /// stop the daemon.
    pub fn load(opts: &PluginOptions) -> Arc<PluginRuntime> {
        Self::load_with_pins(opts, first_party_pins())
    }

    /// [`PluginRuntime::load`] registering every scope with `prewake` (the daemon's key hook).
    pub fn load_prewake(opts: &PluginOptions, prewake: Arc<Prewake>) -> Arc<PluginRuntime> {
        Self::load_full(opts, first_party_pins(), prewake)
    }

    /// [`PluginRuntime::load`] with an explicit pin list (tests).
    pub fn load_with_pins(opts: &PluginOptions, pins: &[Pin]) -> Arc<PluginRuntime> {
        Self::load_full(opts, pins, Arc::new(Prewake::default()))
    }

    fn load_full(opts: &PluginOptions, pins: &[Pin], prewake: Arc<Prewake>) -> Arc<PluginRuntime> {
        let (compiler, note) = match Compiler::new(
            EngineOptions {
                portable: opts.portable,
            },
            opts.cache_dir.as_deref(),
        ) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(error = %e, "plugin engine does not build: plugins are off");
                return Arc::new(Self::empty());
            }
        };
        if let Some(e) = note {
            tracing::warn!(error = %e, "plugin cache unavailable: compiling every start");
        }
        // K0: the first-party system scopes data package (ADR-0031 SY-3/§2.11.4). Missing,
        // unpinned, pin-mismatched or unparsable: every application scope stays SS-0/Unknown.
        let mut system_scopes: Option<Arc<SystemScopes>> = None;
        if let Some(d) = &opts.first_party_dir {
            let dir = d.join(SYSTEM_SCOPES_ID);
            if dir.is_dir() {
                match load_system_scopes(&dir, pins) {
                    Ok(s) => system_scopes = Some(Arc::new(s)),
                    Err(e) => tracing::warn!(
                        error = %e,
                        "system scopes package refused: application scopes stay closed"
                    ),
                }
            } else {
                tracing::warn!("system scopes package missing: application scopes stay closed");
            }
        }
        let activations = Arc::new(ActivationLedger::default());
        let mut first: Vec<Arc<Entry>> = Vec::new();
        if let Some(d) = &opts.first_party_dir {
            for dir in package_dirs(d) {
                let (loaded_pkg, digest) = load_dir_traced_scoped(
                    &dir,
                    Source::Installed,
                    false,
                    Perms::empty(),
                    pins,
                    system_scopes.as_deref(),
                );
                let pkg: Package = match loaded_pkg {
                    Ok(p) => p,
                    Err(e) => {
                        log_refusal(&dir, Source::Installed, digest.as_ref(), &e);
                        continue;
                    }
                };
                // A K0 data package has no component to compile; the system-scopes data was
                // loaded above for classification (never an entry, never a scope plugin).
                if matches!(pkg.manifest.world, World::Data) {
                    tracing::info!(id = %pkg.manifest.id, tier = ?pkg.tier, "plugin data loaded");
                    continue;
                }
                let loaded = match compiler.link(&pkg.wasm, &pkg.digest) {
                    Ok(l) => l,
                    Err(e) => {
                        tracing::warn!(id = %pkg.manifest.id, error = %e, "plugin does not compile or link");
                        continue;
                    }
                };
                // The test knob adds a URL pattern (`file://` allowed) to a first-party plugin
                // only: a third party's scope is its trusted manifest and nothing else (§2.9).
                let extra_urls = opts
                    .url_extra
                    .iter()
                    .filter(|(id, _)| *id == pkg.manifest.id)
                    .filter_map(|(_, p)| match UrlPattern::parse_dev(p) {
                        Ok(u) => Some(u),
                        Err(e) => {
                            tracing::warn!(pattern = %p, error = %e, "extra URL pattern refused");
                            None
                        }
                    })
                    .collect();
                register_catalogs(&pkg.manifest.id, &pkg.catalogs);
                tracing::info!(id = %pkg.manifest.id, tier = ?pkg.tier, "plugin loaded");
                first.push(Arc::new(Entry {
                    manifest: pkg.manifest,
                    tier: pkg.tier,
                    grants: pkg.grants,
                    loaded,
                    extra_urls,
                    digest: pkg.digest,
                    stop: Arc::new(AtomicBool::new(false)),
                    masked_at: Mutex::new(Vec::new()),
                    quarantined: AtomicBool::new(false),
                    activations: Arc::clone(&activations),
                }));
            }
        }
        let local = opts.user_dir.clone().map(|user_dir| LocalLoader {
            user_dir,
            trust_path: opts.trust_file.clone(),
            compiler: compiler.clone(),
            pins: pins.to_vec(),
            scopes: system_scopes.clone(),
            reload_lock: Mutex::new(()),
            table: Mutex::new(LocalTable::default()),
        });
        let rt = Arc::new(PluginRuntime {
            registry: RwLock::new(Arc::new(Registry::new(first.clone()))),
            first,
            local,
            compiler: Some(compiler),
            watcher: Mutex::new(None),
            gov: Arc::new(Governor::default()),
            prewake,
            writer_spin: opts.writer_spin.unwrap_or(D_WINDOW),
            warm_on_arm: opts.warm_on_arm.unwrap_or(false),
            policy: opts.scheduler,
            placement: match (opts.placement, opts.scheduler) {
                (PlacementPolicy::Off, _) => {
                    tracing::info!("cpu placement: off by [plugins] placement");
                    None
                }
                (PlacementPolicy::Auto, SchedulerPolicy::Labels) => {
                    // `labels` wakes every worker on every key: ten spinners in a six-core mask
                    // starve each other (M18a-5: facts at first utterance 0.94 -> 0.43-0.48).
                    tracing::info!("cpu placement: not used with the labels scheduler");
                    None
                }
                (PlacementPolicy::Auto, SchedulerPolicy::Sps) => gorca_rt::topology::auto(),
            },
            synthetic: AtomicBool::new(false),
            structure_optin: AtomicBool::new(true),
            notice_sink: Mutex::new(None),
            system_scopes,
            activations: Arc::clone(&activations),
            placement_shape: opts
                .placement_variant
                .map_or_else(Shape::default, Shape::of),
            sps_k_max: opts.sps_k_max,
            sched_log: opts.sched_log.clone(),
        });
        // The user's packages: scan, check the trust record, activate (ADR-0031 §2.3.3).
        rt.reload_now();
        if !rt.registry().entries.is_empty() {
            match opts.idle_lease {
                IdleLeasePolicy::Off => {
                    tracing::info!("idle-state lease: off by [plugins] idle_lease");
                }
                IdleLeasePolicy::Auto => {
                    let dev = opts
                        .idle_lease_device
                        .as_deref()
                        .unwrap_or_else(|| std::path::Path::new(gorca_rt::pmqos::DEVICE));
                    if let Some(l) =
                        gorca_rt::pmqos::PmQosLease::open(dev, gorca_rt::pmqos::TARGET_US)
                    {
                        rt.prewake.set_idle_hook(Arc::new(LeaseHook(l)));
                    }
                }
            }
        }
        rt
    }

    /// A runtime with no plugins.
    pub fn empty() -> Self {
        Self {
            registry: RwLock::new(Arc::new(Registry::new(Vec::new()))),
            first: Vec::new(),
            local: None,
            compiler: None,
            watcher: Mutex::new(None),
            gov: Arc::new(Governor::default()),
            prewake: Arc::new(Prewake::default()),
            writer_spin: D_WINDOW,
            warm_on_arm: false,
            policy: SchedulerPolicy::default(),
            placement: None,
            placement_shape: Shape::default(),
            sps_k_max: None,
            sched_log: None,
            synthetic: AtomicBool::new(false),
            structure_optin: AtomicBool::new(true),
            notice_sink: Mutex::new(None),
            system_scopes: None,
            activations: Arc::new(ActivationLedger::default()),
        }
    }

    /// The loaded system scopes data (diagnostics and tests): `None` means every application
    /// scope is SS-0/Unknown.
    #[must_use]
    pub fn system_scopes(&self) -> Option<Arc<SystemScopes>> {
        self.system_scopes.clone()
    }

    /// The startup residency plan (ADR-0031 RS-1): first-party interactive packages first,
    /// then trusted interactive packages ordered by their decayed activation count, within the
    /// startup budget. A planning/diagnostics view only: startup adoption is not wired, so
    /// per-scope actors stay on demand.
    #[must_use]
    pub fn residency_plan(&self) -> gorca_plugin_host::residency::Plan {
        let reg = self.registry();
        let candidates: Vec<gorca_plugin_host::residency::Candidate> = reg
            .entries
            .iter()
            .filter(|e| matches!(e.manifest.world, World::Site | World::AppModule))
            .map(|e| gorca_plugin_host::residency::Candidate {
                id: e.manifest.id.clone(),
                first_party: e.tier == TrustTier::FirstParty,
                trusted: e.tier == TrustTier::TrustedThirdParty,
                interactive: e.manifest.priority == Priority::Interactive,
                bytes: u64::from(e.manifest.memory_mib) << 20,
                us: 5_000,
                activations: e.activations.decayed(&e.manifest.id),
            })
            .collect();
        gorca_plugin_host::residency::plan_residents(&candidates)
    }

    /// The current registry (a cheap clone of an `Arc`).
    fn registry(&self) -> Arc<Registry> {
        Arc::clone(
            &self
                .registry
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// The key-down hub the scopes register with.
    pub fn prewake(&self) -> Arc<Prewake> {
        Arc::clone(&self.prewake)
    }

    /// The executor of the `i`-th loaded plugin (benchmarks of the call path only).
    #[doc(hidden)]
    pub fn bench_exec(&self, i: usize) -> Option<Box<dyn Exec>> {
        self.registry().entries.get(i).map(|e| e.exec())
    }

    /// Loaded plugin ids (diagnostics): the running first-party and user-trusted packages.
    pub fn ids(&self) -> Vec<String> {
        self.registry()
            .entries
            .iter()
            .map(|e| e.manifest.id.clone())
            .collect()
    }

    /// How many components the runtime linked (compiled or loaded from the cache) since it
    /// started. A package that is not trusted never adds to it (LS-1).
    pub fn link_count(&self) -> u64 {
        self.compiler.as_ref().map_or(0, Compiler::links)
    }
}

/// Entries of the `GORCA_SCHED_LOG` ring of one scope.
const SCHED_LOG_ENTRIES: usize = 1 << 16;

fn label_of(p: Priority) -> Label {
    match p {
        Priority::Interactive => Label::Interactive,
        Priority::Unlabelled => Label::Unlabelled,
        Priority::Refinement => Label::Refinement,
    }
}

fn tier_of(t: TrustTier) -> Tier {
    match t {
        TrustTier::FirstParty => Tier::First,
        // A user-trusted package is still a third party (ADR-0031 LT-1).
        TrustTier::TrustedThirdParty | TrustTier::Untrusted | TrustTier::Dev => Tier::Third,
    }
}

fn core_tier(t: TrustTier) -> PluginTier {
    match t {
        TrustTier::FirstParty => PluginTier::FirstParty,
        TrustTier::TrustedThirdParty => PluginTier::TrustedThirdParty,
        TrustTier::Untrusted | TrustTier::Dev => PluginTier::Untrusted,
    }
}

impl PluginService for PluginRuntime {
    fn wants_url(&self) -> bool {
        self.registry().wants_url
    }

    fn structure_enabled(&self) -> bool {
        self.synthetic.load(AtomicOrdering::Relaxed)
            && self.structure_optin.load(AtomicOrdering::Relaxed)
    }

    fn set_structure_enabled(&self, on: bool) {
        self.synthetic.store(on, AtomicOrdering::Relaxed);
    }

    fn declares_pass(&self, scope: &ScopeSpec) -> bool {
        // SF-4: `[[input]]` / `[[pass-keys]]` are document-scope features (ADR-0032: the policy
        // lives in the document mirror's NodeData). An application scope has no policy consumer,
        // so an app-module plugin declaring them is inert here and must not arm the toggle.
        if !scope.doc {
            return false;
        }
        let reg = self.registry();
        let scopes = self.system_scopes();
        reg.candidates(scope).into_iter().any(|e| {
            e.matches(scope, scopes.as_deref())
                && e.grants.contains(Perms::INPUT_POLICY)
                && !e.manifest.pass_keys.is_empty()
                && e.manifest.inputs.iter().any(|r| r.pass_keys.is_some())
        })
    }

    fn scope_holds(&self, open: &ScopeSpec, url: &str) -> bool {
        // The security boundary is the origin (SC-1); a scope that opened without a URL never
        // had one to leave.
        match open.url.as_deref() {
            None => true,
            Some(was) => match (origin_of(was), origin_of(url)) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            },
        }
    }

    fn open(
        &self,
        scope: &ScopeSpec,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Box<dyn ScopeRunner>> {
        let reg = self.registry();
        let mut matched: Vec<Arc<Entry>> = reg
            .candidates(scope)
            .into_iter()
            .filter(|e| e.matches(scope, self.system_scopes.as_deref()))
            .map(Arc::clone)
            .collect();
        // At most eight third parties per scope, in id order (SC-7).
        let mut third = 0usize;
        let mut over = 0usize;
        matched.retain(|e| {
            if !e.third_party() {
                return true;
            }
            third += 1;
            if third > MAX_THIRD_PARTY_PER_SCOPE {
                over += 1;
                return false;
            }
            true
        });
        if over > 0 {
            tracing::info!(
                over_limit = over,
                "third-party plugins over the per-scope limit"
            );
        }
        if matched.is_empty() {
            return None;
        }
        let execs: Vec<(u32, Box<dyn Exec>)> = matched
            .iter()
            .enumerate()
            .map(|(i, e)| (u32::try_from(i).unwrap_or(0), e.exec()))
            .collect();
        let for_maker = matched.clone();
        let maker: Box<dyn Fn(u32) -> Option<Box<dyn Exec>> + Send + Sync> = Box::new(move |id| {
            let e = for_maker.get(usize::try_from(id).ok()?)?;
            Some(e.exec())
        });
        let cfg = ActorConfig {
            warm_on_arm: self.warm_on_arm,
            spin: self.writer_spin,
            ..ActorConfig::default()
        };
        let background: Vec<bool> = matched.iter().map(|e| e.background()).collect();
        let place = self
            .placement
            .as_ref()
            .map(|p| gorca_plugin_host::actor::WorkerPlacement {
                cpus: self.placement_shape.worker_masks(p, &background),
            });
        let runner = match ActorRunner::new_placed(execs, maker, cfg, place) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "plugin actors did not start");
                return None;
            }
        };
        // RS-1 counts only entries that actually opened (after the T3 cap and the actor start).
        for e in &matched {
            e.activations.note(&e.manifest.id);
        }
        let plugins: Vec<ScopePlugin> = matched
            .iter()
            .map(|e| {
                ScopePlugin::new(
                    PluginMeta {
                        name: Arc::from(e.manifest.id.as_str()),
                        tier: core_tier(e.tier),
                    },
                    e.manifest.watches.clone(),
                )
                .with_priority(e.manifest.priority)
                .with_entry(Arc::clone(e))
            })
            .collect();
        tracing::info!(app = %scope.app, doc = scope.doc, plugins = matched.len(), scheduler = self.policy.name(), "plugin scope opened");
        let sps = (self.policy == SchedulerPolicy::Sps).then(|| {
            let labels: Vec<(Label, Tier)> = matched
                .iter()
                .map(|e| (label_of(e.manifest.priority), tier_of(e.tier)))
                .collect();
            let mut sched = Scheduler::new(
                &labels,
                SchedParams {
                    kappa: i64::try_from(KAPPA_PROVISIONAL).unwrap_or(21_739),
                    k_max: self.sps_k_max.unwrap_or(SchedParams::default().k_max),
                    ..SchedParams::default()
                },
            );
            if self.sched_log.is_some() {
                sched.record(SCHED_LOG_ENTRIES);
            }
            Arc::new(Sps {
                sched: Mutex::new(sched),
            })
        });
        self.prewake.register(runner.prewake_handle(), sps.clone());
        let mut scope = PluginScope::from_parts_sps(runner, plugins, wake, sps, scope.doc);
        scope.sched_log.clone_from(&self.sched_log);
        scope.writer_cpus = self
            .placement
            .as_ref()
            .and_then(|p| self.placement_shape.writer_mask(p));
        Some(Box::new(scope))
    }

    fn governor(&self) -> Arc<Governor> {
        Arc::clone(&self.gov)
    }
}

/// The slot events of a reply without a heap allocation (at most two).
mod smallvec_events {
    use gorca_plugin_host::call::PluginReply;
    use gorca_plugin_host::slot::Event;

    pub struct Events {
        a: [Option<Event>; 2],
    }

    impl Events {
        pub fn one(e: Event) -> Self {
            Self { a: [Some(e), None] }
        }

        pub fn of(r: &PluginReply) -> Self {
            match r {
                PluginReply::Done {
                    wall_overrun: true, ..
                } => Self {
                    a: [Some(Event::CallOk), Some(Event::WallOverrun)],
                },
                PluginReply::Done { .. } => Self::one(Event::CallOk),
                PluginReply::Fault { kind, .. } => Self::one(Event::Fault(*kind)),
                PluginReply::Cancelled { .. } => Self::one(Event::Cancelled),
            }
        }

        pub fn iter(&self) -> impl Iterator<Item = &Event> {
            self.a.iter().flatten()
        }
    }
}

// ---- the reply queue ---------------------------------------------------------------------

struct Sink {
    q: Mutex<Vec<(PluginReply, Option<ReplyTiming>)>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl ReplySink for Sink {
    fn send(&self, reply: PluginReply) {
        lock(&self.q).push((reply, None));
        (self.wake)();
    }

    fn send_timed(&self, reply: PluginReply, timing: ReplyTiming) {
        lock(&self.q).push((reply, Some(timing)));
        (self.wake)();
    }
}

// ---- the snapshot as a model view --------------------------------------------------------

#[derive(Debug)]
struct RowsView {
    rows: Arc<gorca_core::plugin_port::FrozenRows>,
}

impl ModelView for RowsView {
    fn generation(&self, index: u32) -> Option<u16> {
        self.rows.rows.get(&index).map(|r| r.generation)
    }
    fn role(&self, index: u32) -> Option<u16> {
        self.rows.rows.get(&index).map(|r| r.row.role)
    }
    fn states(&self, index: u32) -> u64 {
        self.rows.rows.get(&index).map_or(0, |r| r.row.states)
    }
    fn name(&self, index: u32) -> Option<String> {
        self.rows
            .rows
            .get(&index)
            .and_then(|r| r.row.name.as_deref().map(str::to_owned))
    }
    fn text(&self, index: u32, start: u32, len: u32) -> Option<String> {
        let t = self.rows.rows.get(&index)?.row.text.as_deref()?;
        let from = usize::try_from(start).ok()?.min(t.len());
        let to = from.saturating_add(usize::try_from(len).ok()?).min(t.len());
        // Byte offsets cut to character boundaries.
        let from = (from..=t.len()).find(|i| t.is_char_boundary(*i))?;
        let to = (to..=t.len()).find(|i| t.is_char_boundary(*i))?;
        Some(t[from..to].to_owned())
    }
    fn attr(&self, index: u32, key: &str) -> Option<String> {
        self.rows
            .rows
            .get(&index)
            .and_then(|r| r.row.attr(key).map(str::to_owned))
    }
    fn parent(&self, index: u32) -> Option<u32> {
        self.rows.rows.get(&index).and_then(|r| r.parent)
    }
    fn children(&self, index: u32, max: u16) -> Vec<u32> {
        self.rows.rows.get(&index).map_or_else(Vec::new, |r| {
            r.children
                .iter()
                .copied()
                .filter(|c| self.rows.rows.contains_key(c))
                .take(usize::from(max))
                .collect()
        })
    }
    fn scope(&self) -> ScopeInfo {
        let s = &self.rows.scope;
        ScopeInfo {
            name: s.app.to_string(),
            engine: s.engine,
            verified: s.verified,
            url: s.url.as_deref().map(str::to_owned),
        }
    }
    fn system_scope(&self, index: u32) -> Option<SystemScope> {
        self.rows
            .rows
            .get(&index)
            .and_then(|r| r.row.secret.then_some(SystemScope::SecretNode))
    }
}

/// The model view of a snapshot, as the jobs read it (benchmarks of the call path only).
#[doc(hidden)]
pub fn bench_view(rows: Arc<gorca_core::plugin_port::FrozenRows>) -> Arc<dyn ModelView> {
    Arc::new(RowsView { rows })
}

// ---- one scope ---------------------------------------------------------------------------

struct ScopePlugin {
    /// Refinement plugins never gate a turn (their jobs go to the background slot).
    priority: Priority,
    meta: PluginMeta,
    watches: Vec<Watch>,
    slot: Slot,
    masked: bool,
    /// Moving average of the guest wall time of a call, seconds (prediction for the split).
    exec_ewma: f64,
    /// The loaded entry: its stop flag ends the plugin in this scope (ADR-0031 §2.3.3).
    entry: Option<Arc<Entry>>,
    /// A third-party plugin ended by a terminal node in this scope (AP-3, fail closed).
    ended: bool,
}

impl ScopePlugin {
    fn with_entry(mut self, e: Arc<Entry>) -> Self {
        self.entry = Some(e);
        self
    }

    /// The plugin must stop (untrusted, disabled, changed, removed, quarantined).
    fn stopped(&self) -> bool {
        self.entry.as_ref().is_some_and(|e| e.stopped())
    }

    fn is_third_party(&self) -> bool {
        self.entry.as_ref().is_some_and(|e| e.third_party())
    }

    fn with_priority(mut self, p: Priority) -> Self {
        self.priority = p;
        self
    }

    fn new(meta: PluginMeta, watches: Vec<Watch>) -> Self {
        let mut slot = Slot::new();
        // The components are pre-loaded (the actors built their instances).
        let _ = slot.event(Event::PreloadDone, Instant::now());
        Self {
            priority: Priority::Interactive,
            meta,
            watches,
            slot,
            masked: false,
            exec_ewma: B2_INTERACTIVE.as_secs_f64() / 4.0,
            entry: None,
            ended: false,
        }
    }
}

/// What the scheduler decided for a job, kept until its reply is observed.
#[derive(Clone, Copy)]
struct PlanInfo {
    a: Assignment,
    waited: bool,
    /// `CLOCK_MONOTONIC` ns at which the plan was made (the send follows within tens of
    /// microseconds; diagnostics only, the observation uses the actor's own hand-off stamp).
    sent_ns: u64,
    /// Trace: turn start, the absolute clamp of the wait, the reserve, the turn number.
    t0_ns: u64,
    clamp_ns: u64,
    reserve_us: u32,
    spent_us: u32,
    turn_seq: u64,
}

struct JobInfo {
    /// The SPS decision for an interactive-class job.
    plan: Option<PlanInfo>,
    /// Sent as an interactive job, with this much time.
    interactive: bool,
    grant: Duration,
    plugin: usize,
    t: u64,
    targets: Vec<u32>,
    slot_epoch: u64,
}

/// The scope's plugins behind the core's runner trait.
struct PluginScope {
    runner: ActorRunner,
    metas: Vec<PluginMeta>,
    plugins: Vec<ScopePlugin>,
    sink: Arc<Sink>,
    next_job: JobId,
    jobs: HashMap<JobId, JobInfo>,
    /// Rotating offset of the progressive-filling ties (MQ-3).
    rotate: usize,
    /// Replies decided locally (a skipped slot), delivered by the next poll.
    synthetic: Vec<Reply>,
    /// Nanoseconds added to the clock the slots see (tests move a backoff to its end without
    /// waiting).
    skew: Arc<std::sync::atomic::AtomicU64>,
    /// The statistical scheduler of the scope (`None` under the `labels` policy).
    sps: Option<Arc<Sps>>,
    /// Where the scheduler's input log goes when the scope closes.
    sched_log: Option<PathBuf>,

    /// Trace only: the number of the SPS turn and when its wait ended.
    turn_seq: u64,
    last_end_ns: u64,
    /// Cost unit of admitting replies after the wait, ns: admitting `n` costs about
    /// `unit * (n + 1)`. Tracks the recent peak (the reserve of the wait covers the tail).
    admit_unit_ns: u64,
    /// The view of the last snapshot a job was built from (shared by the jobs of one turn).
    view_cache: Option<(Arc<gorca_core::plugin_port::FrozenRows>, Arc<dyn ModelView>)>,
    /// Observations of replies, handed to the scheduler off the admission path (next poll that
    /// is not a waited one, or the next turn).
    pending_obs: Vec<(usize, PlanInfo, ReplyTiming, u32, bool)>,
    /// The P cores the writer's waited turn runs on (`None`: no placement).
    writer_cpus: Option<Vec<usize>>,
    /// Holds the writer thread on `writer_cpus` from the start of a waited handoff to `turn_done`.
    pin: gorca_rt::topology::TurnPin,
    /// True for a document scope (ADR-0032 `[[input]]` policy is document-only; SF-4).
    doc: bool,
}

/// The fuel split of an interactive handoff (ADR-0026 section 2.4.2, progressive filling):
/// the pool is `D` minus the entry cost of every job; jobs are served by predicted time
/// ascending (ties broken by the rotating offset) and each gets `min(cap, remaining / left)`;
/// the predicted use returns the rest to the pool.
pub fn progressive_fill(
    pool: Duration,
    cap: Duration,
    predicted: &[Duration],
    rotate: usize,
) -> Vec<Duration> {
    let n = predicted.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|i| (predicted[*i], (i + n - rotate % n.max(1)) % n.max(1)));
    let mut grants = vec![Duration::ZERO; n];
    let mut remaining = pool;
    for (k, i) in order.into_iter().enumerate() {
        let left = u32::try_from(n - k).unwrap_or(1).max(1);
        let a = cap.min(remaining / left);
        grants[i] = a;
        remaining = remaining.saturating_sub(a.min(predicted[i]));
    }
    grants
}

/// Cost of marshalling one job outside the guest fuel (c_max, ADR-0026 section 2.4.2).
const C_MAX: Duration = Duration::from_micros(2);

impl PluginScope {
    #[cfg(test)]
    fn from_parts(
        runner: ActorRunner,
        plugins: Vec<ScopePlugin>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        // Unit tests of the scheduler use the scope as a document scope unless they set it.
        Self::from_parts_sps(runner, plugins, wake, None, true)
    }

    fn from_parts_sps(
        runner: ActorRunner,
        plugins: Vec<ScopePlugin>,
        wake: Arc<dyn Fn() + Send + Sync>,
        sps: Option<Arc<Sps>>,
        doc: bool,
    ) -> Self {
        let metas = plugins.iter().map(|p| p.meta.clone()).collect();
        Self {
            runner,
            metas,
            plugins,
            sink: Arc::new(Sink {
                q: Mutex::new(Vec::new()),
                wake,
            }),
            next_job: 1,
            jobs: HashMap::new(),
            rotate: 0,
            synthetic: Vec::new(),
            skew: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            sps,
            sched_log: None,
            turn_seq: 0,
            last_end_ns: 0,
            admit_unit_ns: ADMIT_UNIT_PRIOR_NS,
            view_cache: None,
            pending_obs: Vec::new(),
            writer_cpus: None,
            pin: gorca_rt::topology::TurnPin::new(),
            doc,
        }
    }

    fn now(&self) -> Instant {
        Instant::now() + Duration::from_nanos(self.skew.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn new_job(
        &mut self,
        plugin: usize,
        job: &Job,
        interactive: bool,
        grant: FuelGrant,
    ) -> Option<DeriveJob> {
        let now = self.now();
        let p = self.plugins.get_mut(plugin)?;
        let targets: Vec<u32> = job.nodes.iter().map(|d| d.node).collect();
        // A stopped plugin gets no more work; the nodes are not retried (it is being masked).
        // An ended third party (terminal node) gets nothing new: the core has already dropped
        // its watches and facts (AP-3).
        if p.ended {
            return None;
        }
        if p.stopped() {
            self.synthetic.push(Reply {
                plugin,
                t: job.t,
                targets,
                body: ReplyBody::Failed {
                    requeue: false,
                    fault: false,
                },
            });
            return None;
        }
        let id = self.next_job;
        self.next_job += 1;
        // A demoted plugin is called as background class only.
        let interactive = interactive && p.slot.interactive_allowed(now);
        match p.slot.event(Event::CallNeeded(id), now) {
            // A busy slot is not a reason to skip: the newest job goes to the actor, displaces
            // the queued one (whose nodes the core re-queues) and runs next.
            Action::Send | Action::Coalesce => {}
            Action::Skip
            | Action::Nothing
            | Action::Preload
            | Action::DropInstance
            | Action::DropInstanceAndNotice
            | Action::DropSlot
            | Action::Impossible => {
                self.synthetic.push(Reply {
                    plugin,
                    t: job.t,
                    targets,
                    body: ReplyBody::Failed {
                        requeue: false,
                        fault: false,
                    },
                });
                return None;
            }
        }
        let slot_epoch = p.slot.slot_epoch();
        self.jobs.insert(
            id,
            JobInfo {
                plan: None,
                interactive,
                grant: grant.time,
                plugin,
                t: job.t,
                targets,
                slot_epoch,
            },
        );
        let nodes = job
            .nodes
            .iter()
            .map(|d: &Dirty| DirtyNode {
                index: d.node,
                watch: d.watch,
                cause: d.cause,
            })
            .collect();
        // One view per snapshot: every plugin of a turn reads the same frozen rows.
        let view: Arc<dyn ModelView> = match &self.view_cache {
            Some((rows, v)) if Arc::ptr_eq(rows, &job.rows) => Arc::clone(v),
            _ => {
                let v: Arc<dyn ModelView> = Arc::new(RowsView {
                    rows: Arc::clone(&job.rows),
                });
                self.view_cache = Some((Arc::clone(&job.rows), Arc::clone(&v)));
                v
            }
        };
        Some(DeriveJob {
            plugin: u32::try_from(plugin).unwrap_or(0),
            job: id,
            slot_epoch,
            interactive,
            epoch: job.t,
            nodes,
            view,
            grant,
            queued_at: Instant::now(),
        })
    }

    /// The SPS handoff (ADR-0026 section 2.4.7.4): one `plan` for the triggered set, every job
    /// dispatched in the same turn in plan order, a hold per waited plugin, and the absolute clamp
    /// `t0 + D - fuse reserve` on the wait.
    fn interactive_sps(
        &mut self,
        sps: &Arc<Sps>,
        t0_ns: u64,
        wait: bool,
        jobs: Vec<Job>,
    ) -> Handoff {
        // Observations of an earlier waited turn that no background poll has handed over yet.
        self.flush_obs();
        let now = gorca_core::plugin_port::now_ns();
        gorca_rt::stage::mark_at(gorca_rt::stage::id::SC_ENTER, 0, now);
        let spent_us = u32::try_from(now.saturating_sub(t0_ns) / 1000).unwrap_or(u32::MAX);
        // A plugin still busy with an earlier job cannot answer inside this wait; a `refinement`
        // plugin never gates a turn. Their jobs are dispatched in this turn as background class
        // (they run next, newest wins) and stay out of the wait.
        let trig: Vec<Triggered> = jobs
            .iter()
            .map(|j| Triggered {
                pid: j.plugin,
                busy: self.jobs.values().any(|i| i.plugin == j.plugin),
            })
            .collect();
        let mask = trig
            .iter()
            .filter(|t| t.pid < 32)
            .fold(0u32, |m, t| m | (1 << t.pid));
        // What follows the wait inside the same turn: fusing, and admitting every reply that is
        // in by then (`unit * (n + 1)`). The planned window assumes the best case, one reply; the
        // runner stops the wait earlier by one unit for every further reply that comes in, so the
        // turn stays inside `D` however many answer. (A reserve for every candidate instead
        // shrank the window by the cost of replies that then never arrived in it.)
        let fuse_ns = u64::try_from(FUSE_RESERVE.as_nanos()).unwrap_or(8_000);
        let unit_ns = self.admit_unit_ns.min(UNIT_CAP_NS);
        let reserve_ns = fuse_ns + unit_ns * 2;
        let plan = {
            let mut s = lock(&sps.sched);
            let plan = s.plan_with(
                &trig,
                TurnTimes {
                    now_us: now / 1000,
                    spent_us: Some(spent_us),
                },
                PlaceMode::Own,
                Some(u32::try_from(reserve_ns / 1000).unwrap_or(u32::MAX)),
            );
            s.end_key(mask);
            plan
        };
        gorca_rt::stage::mark(gorca_rt::stage::id::SC_PLAN, 0);
        self.turn_seq += 1;
        let mut slots: Vec<Option<Job>> = jobs.into_iter().map(Some).collect();
        let mut planned: Vec<PlannedJob> = Vec::with_capacity(slots.len());
        let kappa = KAPPA_PROVISIONAL;
        let mut order: Vec<(usize, Option<Assignment>)> = plan
            .assignments()
            .iter()
            .map(|a| (a.pid, Some(*a)))
            .collect();
        // Jobs the scheduler does not track (more than 32 plugins) go out as background class.
        for j in slots.iter().flatten() {
            if !order.iter().any(|(p, _)| *p == j.plugin) {
                order.push((j.plugin, None));
            }
        }
        for (pid, a) in order {
            let Some(job) = slots
                .iter_mut()
                .find(|j| j.as_ref().is_some_and(|j| j.plugin == pid))
                .and_then(Option::take)
            else {
                continue;
            };
            let refinement = self
                .plugins
                .get(pid)
                .is_some_and(|p| p.priority == Priority::Refinement);
            let busy = trig.iter().any(|t| t.pid == pid && t.busy);
            let grant_us = a.map_or(5, |a| (a.grant_fuel / kappa).clamp(5, 200));
            let grant = FuelGrant::for_time(Duration::from_micros(grant_us), kappa)
                .with_wall(B2_INTERACTIVE);
            let Some(mut d) = self.new_job(pid, &job, true, grant) else {
                continue;
            };
            if busy || refinement || a.is_none() {
                d.interactive = false;
            }
            let hold = a
                .filter(|a| wait && d.interactive && a.hold_us > 0)
                .map(|a| Duration::from_micros(u64::from(a.hold_us)));
            if let (Some(a), true, Some(info)) = (a, d.interactive, self.jobs.get_mut(&d.job)) {
                info.plan = Some(PlanInfo {
                    a,
                    waited: hold.is_some(),
                    sent_ns: now,
                    t0_ns,
                    clamp_ns: t0_ns + 300_000 - reserve_ns,
                    reserve_us: u32::try_from(reserve_ns / 1000).unwrap_or(u32::MAX),
                    spent_us,
                    turn_seq: self.turn_seq,
                });
            }
            planned.push(PlannedJob { job: d, hold });
        }
        gorca_rt::stage::mark(gorca_rt::stage::id::SC_BUILT, 0);
        if planned.is_empty() {
            return Handoff::default();
        }
        let sink: Arc<dyn ReplySink> = Arc::clone(&self.sink) as Arc<dyn ReplySink>;
        let turn = Turn::adaptive(t0_ns, wait, fuse_ns, unit_ns);
        let before_send = gorca_core::plugin_port::now_ns();
        let h = self.runner.interactive_planned(&turn, planned, &sink);
        self.last_end_ns = gorca_core::plugin_port::now_ns();
        if tracing::enabled!(tracing::Level::DEBUG) {
            let end = gorca_core::plugin_port::now_ns();
            tracing::debug!(
                snapshot_to_plan_us = spent_us,
                plan_and_build_us = before_send.saturating_sub(now) / 1000,
                send_and_wait_us = end.saturating_sub(before_send) / 1000,
                turn_so_far_us = end.saturating_sub(t0_ns) / 1000,
                asked = h.asked,
                arrived = h.arrived,
                "sps turn"
            );
        }
        Handoff {
            asked: h.asked,
            arrived: h.arrived,
            waited_ns: u64::try_from(h.waited.as_nanos()).unwrap_or(u64::MAX),
        }
    }

    fn masked_now(p: &ScopePlugin) -> bool {
        p.stopped()
            || matches!(
                p.slot.state(),
                SlotState::Backoff { .. } | SlotState::Disabled
            )
    }
}

/// Resolve a message fact from the plugin's catalog in the UI language; `None` when the
/// catalog lacks it.
fn resolve_msg(ns: &str, id: &str, args: &[(String, String)]) -> Option<String> {
    let a: Vec<(&str, gorca_i18n::Arg<'_>)> = args
        .iter()
        .map(|(k, v)| (k.as_str(), gorca_i18n::Arg::Str(v.as_str())))
        .collect();
    gorca_i18n::ext::format(ns, id, gorca_i18n::language(), &a).filter(|t| !t.is_empty())
}

/// A plugin executor that resolves `Value::Msg` facts on the worker thread, right after the
/// call, in the UI language of that moment. An id the catalog lacks becomes `Value::Other`
/// (dropped at admission).
struct ResolvingExec {
    inner: PluginExec,
    ns: String,
}

impl Exec for ResolvingExec {
    fn run(&mut self, job: &DeriveJob) -> PluginReply {
        let mut r = self.inner.run(job);
        if let PluginReply::Done { effects, .. } = &mut r {
            for e in effects.iter_mut() {
                if let Effect::Assert { value, .. } = e
                    && let Value::Msg { id, args } = value
                {
                    *value = match resolve_msg(&self.ns, id, args) {
                        Some(t) => Value::Text(t),
                        None => Value::Other,
                    };
                }
            }
        }
        r
    }
    fn reset(&mut self) {
        self.inner.reset();
    }
    fn warm(&mut self) {
        self.inner.warm();
    }
    fn warm_call(&mut self, job: &DeriveJob) -> Option<gorca_plugin_host::slot::FaultKind> {
        self.inner.warm_call(job)
    }
}

/// What a log line may say about a fact value: the kind and, for text, its length. Never the
/// text (message contents, names and secrets must not reach a log).
fn value_shape(v: &FactValue) -> String {
    match v {
        FactValue::Absent => "absent".to_owned(),
        FactValue::Code(c) => format!("code({c})"),
        FactValue::Bits(b) => format!("bits({b:#x})"),
        FactValue::Number(n) => format!("number({n})"),
        FactValue::Text(t) => format!("text(len={})", t.len()),
        FactValue::Truth(b) => format!("truth({b})"),
        FactValue::Position { index, count } => format!("position({index} of {count})"),
    }
}

/// The first message fact a plugin returns that its catalog cannot resolve is a warning (the
/// catalog is missing, unreadable or lacks the id); later ones stay debug lines.
fn warn_unresolved_once(ns: &str, id: &str) {
    static SEEN: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    let first = lock(SEEN.get_or_init(Mutex::default)).insert(ns.to_owned());
    if first {
        // The message id is a string the plugin chose: for a third party it can carry page text or
        // an address, so only its length is logged (ADR-0031 LG-2).
        tracing::warn!(
            plugin = ns,
            id_len = id.len(),
            "plugin message not in its catalog: the fact is dropped (further ones are debug lines)"
        );
    }
}

/// The `facts.hide` / `facts.unhide` effects of a call on node targets, in call order, plus
/// the count of selector-targeted hide effects the W facts lane cannot resolve yet (S-5): they
/// are reported to the core as unsupported and counted, never silently applied or dropped.
fn hides_of(effects: &[Effect]) -> (Vec<HideEffect>, u32) {
    let mut hides = Vec::new();
    let mut unsupported = 0u32;
    for e in effects {
        match e {
            Effect::Hide {
                target: Target::Node(node),
                hide,
            } => hides.push(HideEffect {
                node: *node,
                hide: *hide,
            }),
            Effect::Hide {
                target: Target::Selector(_),
                ..
            } => unsupported = unsupported.saturating_add(1),
            _ => {}
        }
    }
    (hides, unsupported)
}

fn effects_of(effects: Vec<Effect>, ns: &str) -> Vec<FactEffect> {
    let mut out = Vec::new();
    for e in effects {
        match e {
            Effect::Assert {
                target: Target::Node(node),
                group,
                layer,
                value,
            } => {
                let value = match value {
                    Value::Absent => FactValue::Absent,
                    Value::Code(c) => FactValue::Code(c),
                    Value::Bits(b) => FactValue::Bits(b),
                    Value::Number(n) => FactValue::Number(n),
                    Value::Text(t) => FactValue::Text(Arc::from(t)),
                    Value::Truth(b) => FactValue::Truth(b),
                    Value::Position { index, count } => FactValue::Position { index, count },
                    Value::Msg { id, args } => {
                        // Resolved from the plugin's own catalog in the UI language of this
                        // moment; an id the catalog lacks drops the fact.
                        let Some(t) = resolve_msg(ns, &id, &args) else {
                            warn_unresolved_once(ns, &id);
                            tracing::debug!(
                                node,
                                group,
                                id_len = id.len(),
                                "plugin message not in its catalog"
                            );
                            continue;
                        };
                        FactValue::Text(Arc::from(t))
                    }
                    Value::Other => continue,
                };
                tracing::debug!(node, group, patch = layer == 0, value = %value_shape(&value), "plugin fact");
                out.push(FactEffect {
                    node,
                    group,
                    value: Some(value),
                    patch: layer == 0,
                });
            }
            Effect::Retract {
                target: Target::Node(node),
                group,
            } => out.push(FactEffect {
                node,
                group,
                value: None,
                patch: true,
            }),
            // The text of a plugin's log line is plugin-derived and may hold page content: only
            // its length reaches the log.
            Effect::Log(level, msg) => tracing::debug!(level, text_len = msg.len(), "plugin log"),
            // Selectors, hide, categories and the R-lane effects are not applied in W (later
            // slices); they are dropped, never an error.
            Effect::Extent { .. }
            | Effect::VActionOffer { .. }
            | Effect::VActionWithdraw { .. }
            | Effect::Group { .. }
            | Effect::Ungroup { .. }
            | Effect::Assert { .. }
            | Effect::Retract { .. }
            | Effect::Hide { .. }
            | Effect::Category { .. }
            | Effect::Say { .. }
            | Effect::Cue(_)
            | Effect::Act(_) => {}
        }
    }
    out
}

/// The `structure.set-extent` effects of a call, in the core's terms (ADR-0030 RL-2).
fn extents_of(effects: &[Effect]) -> Vec<ExtentEffect> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Extent { node, open_ended } => Some(ExtentEffect {
                node: *node,
                open_ended: *open_ended,
            }),
            _ => None,
        })
        .collect()
}

/// Convert a host-side member/span to the core model (ADR-0029).
fn core_member(m: gorca_plugin_host::host::MemberData) -> gorca_model::MemberSpec {
    use gorca_plugin_host::host::MemberData;
    match m {
        MemberData::Node(i) => gorca_model::MemberSpec::Node(u64::from(i)),
        MemberData::FirstChild => gorca_model::MemberSpec::FirstChild,
        MemberData::FirstMatch(id) => gorca_model::MemberSpec::FirstMatch(id),
        MemberData::LastMatch(id) => gorca_model::MemberSpec::LastMatch(id),
    }
}

fn core_span(s: gorca_plugin_host::host::SpanData) -> gorca_model::SpanSpec {
    use gorca_plugin_host::host::SpanData;
    match s {
        SpanData::Range(a, b) => gorca_model::SpanSpec::Range(core_member(a), core_member(b)),
        SpanData::Until(a, id) => gorca_model::SpanSpec::Until(core_member(a), id),
        SpanData::Set(id) => gorca_model::SpanSpec::Set(id),
    }
}

/// The `structure.group`/`ungroup` effects of a call in the core's terms: labels resolved from
/// the plugin's own catalog (an unresolved name drops the declaration).
fn groups_of(effects: &[Effect], p: &ScopePlugin) -> Vec<GroupEffect> {
    let ns = p.meta.name.as_ref();
    let display: Arc<str> = p.entry.as_ref().map_or_else(
        || Arc::clone(&p.meta.name),
        |e| Arc::from(e.manifest.name.as_str()),
    );
    let first_party = p.meta.tier == PluginTier::FirstParty;
    let owner = gorca_model::VActOwner {
        id: Arc::clone(&p.meta.name),
        name: display,
        first_party,
        tainted: !first_party,
    };
    let mut out = Vec::new();
    for e in effects {
        match e {
            Effect::Group { parent, group } => {
                let Some(role) = gorca_model::SynthRole::from_code(group.role) else {
                    continue;
                };
                // ADR-0029 section 2.3: the grant lists the roles the package may declare.
                if !p
                    .entry
                    .as_ref()
                    .is_some_and(|e| e.manifest.structure_roles.contains(&group.role))
                {
                    continue;
                }
                let name = if group.name_id.is_empty() && !role.requires_name() {
                    String::new()
                } else {
                    let Some(name) = resolve_msg(ns, &group.name_id, &group.name_args) else {
                        warn_unresolved_once(ns, &group.name_id);
                        continue;
                    };
                    if role.requires_name() && name.trim().is_empty() {
                        continue;
                    }
                    name
                };
                out.push(GroupEffect::Group {
                    parent: *parent,
                    spec: gorca_model::VGroupSpec {
                        owner: owner.clone(),
                        group: gorca_model::VGroup {
                            id: group.id,
                            role,
                            name: Arc::from(name),
                            span: core_span(group.span),
                        },
                    },
                });
            }
            Effect::Ungroup { parent, id } => out.push(GroupEffect::Ungroup {
                parent: *parent,
                id: *id,
            }),
            _ => {}
        }
    }
    out
}

/// The `[[vgroup]]` rows and `[[selector]]` rows of one plugin in the core's terms (ADR-0029).
/// Empty unless the plugin holds the `structure` grant and its selected roles.
fn vgroup_decls(e: &Entry) -> (Vec<VGroupDecl>, Vec<usize>, Vec<gorca_model::VSelector>) {
    vgroup_decls_with(&e.manifest, e.grants, e.tier)
}

fn vgroup_decls_with(
    manifest: &gorca_plugin_host::package::Manifest,
    grants: Perms,
    tier: TrustTier,
) -> (Vec<VGroupDecl>, Vec<usize>, Vec<gorca_model::VSelector>) {
    use gorca_model::{MemberSpec, SpanSpec, VActOwner, VSelector};
    use gorca_plugin_host::package::{MemberRow, SpanRow};
    if !grants.contains(Perms::STRUCTURE) {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let owner_id: Arc<str> = Arc::from(manifest.id.as_str());
    let selectors: Vec<VSelector> = manifest
        .action_selectors
        .iter()
        .map(|s| VSelector {
            owner: Arc::clone(&owner_id),
            id: s.id,
            tag: s.tag.as_deref().map(Arc::from),
            class: s.class.as_deref().map(Arc::from),
            aria_role: s.aria_role.as_deref().map(Arc::from),
        })
        .collect();
    let first_party = tier == TrustTier::FirstParty;
    let owner = VActOwner {
        id: Arc::clone(&owner_id),
        name: Arc::from(manifest.name.as_str()),
        first_party,
        tainted: !first_party,
    };
    let member = |m: MemberRow| -> MemberSpec {
        match m {
            MemberRow::FirstChild => MemberSpec::FirstChild,
            MemberRow::FirstMatch(id) => MemberSpec::FirstMatch(id),
            MemberRow::LastMatch(id) => MemberSpec::LastMatch(id),
        }
    };
    let span = |s: SpanRow| -> SpanSpec {
        match s {
            SpanRow::Range(a, b) => SpanSpec::Range(member(a), member(b)),
            SpanRow::Until(a, id) => SpanSpec::Until(member(a), id),
            SpanRow::Set(id) => SpanSpec::Set(id),
        }
    };
    let mut decls = Vec::new();
    let mut rows = Vec::new();
    for (raw, row) in manifest.vgroup_rows.iter().enumerate() {
        if !manifest.structure_roles.contains(&row.role) {
            continue;
        }
        let Some(role) = gorca_model::SynthRole::from_code(row.role) else {
            continue;
        };
        let name = if row.name.is_empty() {
            Arc::from("")
        } else {
            let Some(name) = resolve_msg(&manifest.id, &row.name, &[]) else {
                warn_unresolved_once(&manifest.id, &row.name);
                continue;
            };
            Arc::from(name)
        };
        let on = match row.parent {
            gorca_plugin_host::package::VGroupOn::Watch(id) => CoreVGroupOn::Watch(id),
            gorca_plugin_host::package::VGroupOn::Selector(id) => CoreVGroupOn::Selector(id),
        };
        decls.push(VGroupDecl {
            on,
            spec: gorca_model::VGroupSpec {
                owner: owner.clone(),
                group: gorca_model::VGroup {
                    id: row.id,
                    role,
                    name,
                    span: span(row.span),
                },
            },
        });
        rows.push(raw);
    }
    (decls, rows, selectors)
}

/// A `[[watch]]` matches a row: the web attribute keys plus the additive application keys
/// `role` (registry name of the observed semantic role) and `accessible-id` (AP-8).
fn watch_hits(w: &gorca_plugin_host::package::Watch, row: &Row) -> bool {
    let role = gorca_model::sem::SemRole::from_code(row.role).map(gorca_model::sem::SemRole::name);
    w.matches_ext(
        row.tag.as_deref(),
        row.class.as_deref(),
        row.aria_role.as_deref(),
        role,
        row.dom_id.as_deref(),
    )
}

/// The `[[vgroup]]` rows of `row` for plugin `e`: compacted declaration indices.
fn vgroup_matches(e: &Entry, row: &Row) -> Vec<usize> {
    if !e.grants.contains(Perms::STRUCTURE) || row.secret {
        return Vec::new();
    }
    let (_, kept, _) = vgroup_decls(e);
    vgroup_match_rows(&e.manifest, &kept, row)
}

fn vgroup_match_rows(
    manifest: &gorca_plugin_host::package::Manifest,
    kept: &[usize],
    row: &Row,
) -> Vec<usize> {
    let mut out = Vec::new();
    for (decl_index, raw) in kept.iter().copied().enumerate() {
        let Some(decl) = manifest.vgroup_rows.get(raw) else {
            continue;
        };
        let hit = match decl.parent {
            gorca_plugin_host::package::VGroupOn::Watch(id) => manifest
                .watches
                .iter()
                .any(|w| w.id == id && watch_hits(w, row)),
            gorca_plugin_host::package::VGroupOn::Selector(id) => {
                manifest.action_selectors.iter().any(|s| {
                    s.id == id
                        && s.matches(
                            row.tag.as_deref(),
                            row.class.as_deref(),
                            row.aria_role.as_deref(),
                        )
                })
            }
        };
        if hit {
            out.push(decl_index);
        }
    }
    out
}

/// Convert a host-side step to the core model.
fn core_step(s: gorca_plugin_host::host::VStep, web_events: bool) -> gorca_model::VActStep {
    use gorca_model::{
        VActAim, VActAwait, VActButton, VActChord, VActHover, VActPointer, VActStep, VActTarget,
    };
    fn target(t: gorca_plugin_host::host::VTarget) -> VActTarget {
        match t {
            gorca_plugin_host::host::VTarget::Host => VActTarget::Host,
            gorca_plugin_host::host::VTarget::Sub(n) => VActTarget::Sub(u64::from(n)),
            gorca_plugin_host::host::VTarget::SubMatch(id) => VActTarget::SubMatch(id),
            gorca_plugin_host::host::VTarget::Awaited => VActTarget::Awaited,
        }
    }
    fn aim(a: gorca_plugin_host::host::VAim) -> VActAim {
        match a {
            gorca_plugin_host::host::VAim::Centre => VActAim::Centre,
            gorca_plugin_host::host::VAim::At { x, y } => VActAim::At { x, y },
            gorca_plugin_host::host::VAim::Outside(t) => VActAim::Outside(target(t)),
        }
    }
    match s {
        gorca_plugin_host::host::VStep::Invoke(t, c) => {
            VActStep::Invoke(target(t), gorca_model::ActionClass::from_code(c))
        }
        gorca_plugin_host::host::VStep::Focus(t) => VActStep::Focus(target(t)),
        gorca_plugin_host::host::VStep::ScrollIntoView(t) => VActStep::ScrollIntoView(target(t)),
        gorca_plugin_host::host::VStep::Cursor(t) => VActStep::Cursor(target(t)),
        gorca_plugin_host::host::VStep::Pointer(p) => VActStep::Pointer(VActPointer {
            target: target(p.target),
            button: match p.button {
                gorca_plugin_host::host::VButton::Left => VActButton::Left,
                gorca_plugin_host::host::VButton::Middle => VActButton::Middle,
                gorca_plugin_host::host::VButton::Right => VActButton::Right,
            },
            clicks: p.clicks,
            aim: aim(p.aim),
        }),
        gorca_plugin_host::host::VStep::Hover(h) => VActStep::Hover(VActHover {
            target: target(h.target),
            aim: aim(h.aim),
        }),
        gorca_plugin_host::host::VStep::Keys(k) => VActStep::Keys(
            k.into_iter()
                .map(|c| VActChord {
                    keysym: c.keysym,
                    mods: c.mods,
                })
                .collect(),
        ),
        gorca_plugin_host::host::VStep::Await(a) => VActStep::Await(VActAwait {
            selector: a.selector,
            within_ms: a.within_ms,
        }),
        gorca_plugin_host::host::VStep::Activate(a) => {
            VActStep::Activate(gorca_model::VActActivate {
                target: target(a.target),
                intent: match a.intent {
                    gorca_plugin_host::host::ActivateIntent::Primary => {
                        gorca_model::ActivateIntent::Primary
                    }
                    gorca_plugin_host::host::ActivateIntent::DoubleClick => {
                        gorca_model::ActivateIntent::DoubleClick
                    }
                    gorca_plugin_host::host::ActivateIntent::ContextMenu => {
                        gorca_model::ActivateIntent::ContextMenu
                    }
                    gorca_plugin_host::host::ActivateIntent::Toggle => {
                        gorca_model::ActivateIntent::Toggle
                    }
                    gorca_plugin_host::host::ActivateIntent::Select => {
                        gorca_model::ActivateIntent::Select
                    }
                    gorca_plugin_host::host::ActivateIntent::Expand => {
                        gorca_model::ActivateIntent::Expand
                    }
                },
                verify: a.verify.map(|v| gorca_model::VerifySpec {
                    kind: match v.kind {
                        gorca_plugin_host::host::VerifyKind::State => {
                            gorca_model::VerifyKind::State
                        }
                        gorca_plugin_host::host::VerifyKind::Children => {
                            gorca_model::VerifyKind::Children
                        }
                        gorca_plugin_host::host::VerifyKind::FocusOrWindow => {
                            gorca_model::VerifyKind::FocusOrWindow
                        }
                        gorca_plugin_host::host::VerifyKind::Any => gorca_model::VerifyKind::Any,
                    },
                    within_ms: v.within_ms,
                }),
                web_events,
            })
        }
    }
}

/// The `vactions` effects of a call in the core's terms: labels resolved from the plugin's own
/// catalog in the UI language of this moment (an unresolved label drops the offer).
fn vacts_of(effects: &[Effect], p: &ScopePlugin) -> Vec<VActionEffect> {
    let ns = p.meta.name.as_ref();
    let display: Arc<str> = p.entry.as_ref().map_or_else(
        || Arc::clone(&p.meta.name),
        |e| Arc::from(e.manifest.name.as_str()),
    );
    let first_party = p.meta.tier == PluginTier::FirstParty;
    let web_events = p
        .entry
        .as_ref()
        .is_some_and(|e| e.grants.contains(Perms::WEB_EVENTS));
    let owner = gorca_model::VActOwner {
        id: Arc::clone(&p.meta.name),
        name: display,
        first_party,
        tainted: !first_party,
    };
    let mut out = Vec::new();
    for e in effects {
        match e {
            Effect::VActionOffer { node, action } => {
                let Some(label) = resolve_msg(ns, &action.label_id, &action.label_args) else {
                    warn_unresolved_once(ns, &action.label_id);
                    continue;
                };
                if action.steps.is_empty() || action.steps.len() > gorca_model::vact::MAX_VACT_STEPS
                {
                    continue;
                }
                let steps = action
                    .steps
                    .iter()
                    .cloned()
                    .map(|s| core_step(s, web_events))
                    .collect();
                out.push(VActionEffect::Offer {
                    node: *node,
                    action: gorca_model::VAction {
                        owner: owner.clone(),
                        id: action.id,
                        label: Arc::from(label),
                        kind: gorca_model::VActKind::from_code(action.kind),
                        primary: action.primary,
                        show: if action.show_checkbox {
                            gorca_model::ShowAs::Checkbox
                        } else if action.show_button {
                            gorca_model::ShowAs::Button
                        } else {
                            gorca_model::ShowAs::Attached
                        },
                        steps,
                        basis: 0,
                    },
                });
            }
            Effect::VActionWithdraw { node, id } => out.push(VActionEffect::Withdraw {
                node: *node,
                id: *id,
            }),
            _ => {}
        }
    }
    out
}

/// The manifest `[[vaction]]` rows and `[[selector]]` rows of one plugin in the core's terms
/// (ADR-0028 §2.7). Empty unless the plugin holds the `offer-actions` grant. Returns the
/// compacted declarations, the manifest row index of each declaration (parallel vector) and the
/// owner-scoped selectors. Every row is checked against the *effective* grants (consent included),
/// the T3 await ordering and the declared chords (ADR-0032 §4.5, KS-1).
fn vaction_decls(e: &Entry) -> (Vec<VActionDecl>, Vec<usize>, Vec<gorca_model::VSelector>) {
    vaction_decls_with(&e.manifest, e.grants, e.tier)
}

fn vaction_decls_with(
    manifest: &gorca_plugin_host::package::Manifest,
    grants: Perms,
    tier: TrustTier,
) -> (Vec<VActionDecl>, Vec<usize>, Vec<gorca_model::VSelector>) {
    use gorca_model::{
        VActAim, VActAwait, VActButton, VActChord, VActHover, VActPointer, VActStep, VActTarget,
        VSelector,
    };
    use gorca_plugin_host::package::{
        AimRow, ButtonRow, ShowRow, VActionOn, VStepRow, VTargetRow, chord_is_declared, step_grant,
    };
    if !grants.contains(Perms::OFFER_ACTIONS) {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let owner_id: Arc<str> = Arc::from(manifest.id.as_str());
    let selectors: Vec<VSelector> = manifest
        .action_selectors
        .iter()
        .map(|s| VSelector {
            owner: Arc::clone(&owner_id),
            id: s.id,
            tag: s.tag.as_deref().map(Arc::from),
            class: s.class.as_deref().map(Arc::from),
            aria_role: s.aria_role.as_deref().map(Arc::from),
        })
        .collect();
    let first_party = tier == TrustTier::FirstParty;
    let owner = gorca_model::VActOwner {
        id: Arc::clone(&owner_id),
        name: Arc::from(manifest.name.as_str()),
        first_party,
        tainted: !first_party,
    };
    let target = |t: VTargetRow| -> VActTarget {
        match t {
            VTargetRow::Host => VActTarget::Host,
            VTargetRow::SubMatch(id) => VActTarget::SubMatch(id),
            VTargetRow::Awaited => VActTarget::Awaited,
        }
    };
    let aim = |a: AimRow| -> VActAim {
        match a {
            AimRow::Centre => VActAim::Centre,
            AimRow::At { x, y } => VActAim::At { x, y },
            AimRow::Outside(t) => VActAim::Outside(target(t)),
        }
    };
    let step = |s: &VStepRow| -> Option<VActStep> {
        Some(match s {
            VStepRow::Invoke(t, c) => {
                VActStep::Invoke(target(*t), gorca_model::ActionClass::from_code(*c))
            }
            VStepRow::Focus(t) => VActStep::Focus(target(*t)),
            VStepRow::ScrollIntoView(t) => VActStep::ScrollIntoView(target(*t)),
            VStepRow::Cursor(t) => VActStep::Cursor(target(*t)),
            VStepRow::Pointer(p) => VActStep::Pointer(VActPointer {
                target: target(p.target),
                button: match p.button {
                    ButtonRow::Left => VActButton::Left,
                    ButtonRow::Middle => VActButton::Middle,
                    ButtonRow::Right => VActButton::Right,
                },
                clicks: p.clicks,
                aim: aim(p.aim),
            }),
            VStepRow::Hover(h) => VActStep::Hover(VActHover {
                target: target(h.target),
                aim: aim(h.aim),
            }),
            VStepRow::Keys(k) => VActStep::Keys(
                k.iter()
                    .map(|c| VActChord {
                        keysym: c.keysym,
                        mods: c.mods,
                    })
                    .collect(),
            ),
            VStepRow::Await(a) => VActStep::Await(VActAwait {
                selector: a.selector,
                within_ms: a.within_ms,
            }),
            VStepRow::Activate(a) => VActStep::Activate(gorca_model::VActActivate {
                target: target(a.target),
                intent: match a.intent {
                    gorca_plugin_host::package::ActivateIntentRow::Primary => {
                        gorca_model::ActivateIntent::Primary
                    }
                    gorca_plugin_host::package::ActivateIntentRow::DoubleClick => {
                        gorca_model::ActivateIntent::DoubleClick
                    }
                    gorca_plugin_host::package::ActivateIntentRow::ContextMenu => {
                        gorca_model::ActivateIntent::ContextMenu
                    }
                    gorca_plugin_host::package::ActivateIntentRow::Toggle => {
                        gorca_model::ActivateIntent::Toggle
                    }
                    gorca_plugin_host::package::ActivateIntentRow::Select => {
                        gorca_model::ActivateIntent::Select
                    }
                    gorca_plugin_host::package::ActivateIntentRow::Expand => {
                        gorca_model::ActivateIntent::Expand
                    }
                },
                verify: a.verify.map(|v| gorca_model::VerifySpec {
                    kind: match v.kind {
                        gorca_plugin_host::package::VerifyKindRow::State => {
                            gorca_model::VerifyKind::State
                        }
                        gorca_plugin_host::package::VerifyKindRow::Children => {
                            gorca_model::VerifyKind::Children
                        }
                        gorca_plugin_host::package::VerifyKindRow::FocusOrWindow => {
                            gorca_model::VerifyKind::FocusOrWindow
                        }
                        gorca_plugin_host::package::VerifyKindRow::Any => {
                            gorca_model::VerifyKind::Any
                        }
                    },
                    within_ms: v.within_ms,
                }),
                web_events: grants.contains(Perms::WEB_EVENTS),
            }),
        })
    };
    // The effective plan check: every step's own grant (consent included), the T3 await
    // ordering and KS-1 chord membership. A row that fails is not offered at all.
    let plan_allowed = |steps: &[VStepRow]| -> bool {
        let mut after_action = false;
        for s in steps {
            if let Some(g) = step_grant(s.kind())
                && !grants.contains(g)
            {
                return false;
            }
            if matches!(s, VStepRow::Pointer(_) | VStepRow::Hover(_)) && !first_party {
                return false;
            }
            if matches!(s, VStepRow::Activate(_)) && !first_party {
                return false;
            }
            if matches!(s, VStepRow::Await(_)) && !first_party && !after_action {
                return false;
            }
            if matches!(
                s,
                VStepRow::Invoke(..)
                    | VStepRow::Focus(_)
                    | VStepRow::Hover(_)
                    | VStepRow::Activate(_)
            ) {
                after_action = true;
            }
            if let VStepRow::Keys(chords) = s {
                for c in chords {
                    if !chord_is_declared(&manifest.key_chords, c.keysym, c.mods) {
                        return false;
                    }
                }
            }
        }
        true
    };
    let mut decls = Vec::new();
    let mut rows = Vec::new();
    for (raw, row) in manifest.vaction_rows.iter().enumerate() {
        let Some(label) = resolve_msg(&manifest.id, &row.label, &[]) else {
            warn_unresolved_once(&manifest.id, &row.label);
            continue;
        };
        if row.steps.is_empty() || row.steps.len() > gorca_model::vact::MAX_VACT_STEPS {
            continue;
        }
        if !plan_allowed(&row.steps) {
            continue;
        }
        let Some(steps) = row.steps.iter().map(step).collect() else {
            continue;
        };
        let kind = gorca_model::VActKind::from_code(row.kind);
        let primary = row.primary && first_party && !kind.is_destructive();
        let show = match row.show {
            ShowRow::Button if first_party => gorca_model::ShowAs::Button,
            ShowRow::Checkbox if !first_party => gorca_model::ShowAs::Attached,
            ShowRow::Checkbox
                if matches!(
                    kind,
                    gorca_model::VActKind::Toggle | gorca_model::VActKind::Select
                ) && !kind.is_destructive() =>
            {
                gorca_model::ShowAs::Checkbox
            }
            ShowRow::Checkbox => continue,
            ShowRow::Attached | ShowRow::Button => gorca_model::ShowAs::Attached,
        };
        let on = match row.on {
            VActionOn::Watch(id) => CoreVActionOn::Watch(id),
            VActionOn::Selector(id) => CoreVActionOn::Selector(id),
        };
        decls.push(VActionDecl {
            on,
            action: gorca_model::VAction {
                owner: owner.clone(),
                id: row.id,
                label: Arc::from(label),
                kind,
                primary,
                show,
                steps,
                basis: 0,
            },
        });
        rows.push(raw);
    }
    (decls, rows, selectors)
}

/// The `[[vaction]]` rows of `row` for plugin `p`: `(plugin, decl index)` pairs. Indices are into
/// the same compacted declaration vector [`vaction_decls`] returns, never raw manifest rows.
fn vaction_matches(e: &Entry, row: &Row) -> Vec<usize> {
    if !e.grants.contains(Perms::OFFER_ACTIONS) || row.secret {
        return Vec::new();
    }
    let (_, kept, _) = vaction_decls(e);
    vaction_match_rows(&e.manifest, &kept, row)
}

fn vaction_match_rows(
    manifest: &gorca_plugin_host::package::Manifest,
    kept: &[usize],
    row: &Row,
) -> Vec<usize> {
    let mut out = Vec::new();
    for (decl_index, raw) in kept.iter().copied().enumerate() {
        let Some(decl) = manifest.vaction_rows.get(raw) else {
            continue;
        };
        let hit = match decl.on {
            gorca_plugin_host::package::VActionOn::Watch(id) => manifest
                .watches
                .iter()
                .any(|w| w.id == id && watch_hits(w, row)),
            gorca_plugin_host::package::VActionOn::Selector(id) => {
                manifest.action_selectors.iter().any(|s| {
                    s.id == id
                        && s.matches(
                            row.tag.as_deref(),
                            row.class.as_deref(),
                            row.aria_role.as_deref(),
                        )
                })
            }
        };
        if hit {
            out.push(decl_index);
        }
    }
    out
}

/// The `[[input]]` rows of a plugin in the core's terms (ADR-0032). Empty unless the plugin holds
/// the `input-policy` grant: a manifest alone never gives a plugin a say over keys.
fn input_decls(e: &Entry) -> Vec<gorca_core::plugin_port::InputDecl> {
    use gorca_core::plugin_port::{InputDecl, InputOn as CoreOn};
    use gorca_model::{ItemFocus, PassSet};
    use gorca_plugin_host::package::{InputOn, ItemRule};
    if !e.grants.contains(Perms::INPUT_POLICY) {
        return Vec::new();
    }
    let owner: Arc<str> = Arc::from(e.manifest.name.as_str());
    let sets: Vec<Arc<PassSet>> = e
        .manifest
        .pass_keys
        .iter()
        .map(|s| {
            Arc::new(PassSet {
                owner: Arc::clone(&owner),
                id: s.id,
                chords: s.chords.iter().map(|c| Arc::from(c.to_string())).collect(),
            })
        })
        .collect();
    e.manifest
        .inputs
        .iter()
        .map(|r| InputDecl {
            on: match r.on {
                InputOn::Watch(w) => CoreOn::Watch(w),
                InputOn::Page => CoreOn::Page,
            },
            items: match r.items {
                None => ItemFocus::Inherit,
                Some(ItemRule::Browse) => ItemFocus::Browse,
                Some(ItemRule::Core) => ItemFocus::Core,
            },
            pass: r
                .pass_keys
                .and_then(|id| sets.iter().find(|s| s.id == id))
                .cloned(),
        })
        .collect()
}

/// The fact-source declaration of one loaded plugin package: its tier, effective
/// `contribute-facts` permission and manifest contribution shape reduce to an ADR-0024 grant.
fn plugin_fact_spec(e: &Entry, policy: GrantPolicy) -> Option<FactSourceSpec> {
    plugin_fact_spec_for(
        &e.manifest.id,
        e.tier,
        e.grants,
        e.manifest.contribute_facts.as_ref(),
        policy,
    )
}

/// Reduce a loaded package's manifest and effective permissions to a fact-source spec. The
/// package never chooses its tier, class or grant; a class mismatch, an invalid contribution
/// table, missing effective permission or safe mode all return `None`.
fn plugin_fact_spec_for(
    id: &str,
    tier: TrustTier,
    grants: Perms,
    contribution: Option<&gorca_plugin_host::package::ContributeFacts>,
    policy: GrantPolicy,
) -> Option<FactSourceSpec> {
    let class = match contribution.and_then(|c| c.class.as_deref()) {
        None | Some("inferred") => SourceClass::Inferred,
        Some("secondary") => SourceClass::Secondary,
        Some(_) => return None,
    };
    let name: Arc<str> = Arc::from(id);
    let descriptor = SourceDescriptor {
        name: Arc::clone(&name),
        class,
        version: (1, 0),
        anchors: AnchorKinds::NONE,
        wants: InputNeeds::NONE,
    };
    let fact_tier = fact_tier(tier);
    let grant = effective_fact_grant(&descriptor, grants, tier, policy.safe_mode, contribution)?;
    let identity = extension_identity(&name, &name, fact_tier);
    Some(FactSourceSpec {
        descriptor,
        identity,
        grant,
    })
}

impl ScopeRunner for PluginScope {
    fn plugins(&self) -> &[PluginMeta] {
        &self.metas
    }

    fn fact_sources(&self, policy: GrantPolicy) -> Vec<Option<FactSourceSpec>> {
        self.plugins
            .iter()
            .map(|p| match p.entry.as_ref() {
                Some(e) => plugin_fact_spec(e, policy),
                None => default_fact_sources(std::slice::from_ref(&p.meta), policy)
                    .into_iter()
                    .next()
                    .flatten(),
            })
            .collect()
    }

    fn inputs(&self) -> Vec<Vec<gorca_core::plugin_port::InputDecl>> {
        if !self.doc {
            // SF-4: `[[input]]` is a document-scope feature; an application scope carries no
            // node policies (the app actor has no consumer for them).
            return self.plugins.iter().map(|_| Vec::new()).collect();
        }
        self.plugins
            .iter()
            .map(|p| p.entry.as_ref().map(|e| input_decls(e)).unwrap_or_default())
            .collect()
    }

    fn vaction_decls(&self) -> Vec<Vec<VActionDecl>> {
        self.plugins
            .iter()
            .map(|p| {
                p.entry
                    .as_ref()
                    .map(|e| vaction_decls(e).0)
                    .unwrap_or_default()
            })
            .collect()
    }

    fn vaction_selectors(&self) -> Vec<Vec<gorca_model::VSelector>> {
        self.plugins
            .iter()
            .map(|p| {
                p.entry
                    .as_ref()
                    .map(|e| vaction_decls(e).2)
                    .unwrap_or_default()
            })
            .collect()
    }

    fn vaction_matches(&self, row: &Row) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        if row.secret {
            return out;
        }
        for (i, p) in self.plugins.iter().enumerate() {
            if p.ended {
                continue;
            }
            let Some(e) = p.entry.as_ref() else { continue };
            for idx in vaction_matches(e, row) {
                out.push((i, idx));
            }
        }
        out
    }

    fn vgroup_decls(&self) -> Vec<Vec<VGroupDecl>> {
        self.plugins
            .iter()
            .map(|p| {
                p.entry
                    .as_ref()
                    .map(|e| vgroup_decls(e).0)
                    .unwrap_or_default()
            })
            .collect()
    }

    fn vgroup_selectors(&self) -> Vec<Vec<gorca_model::VSelector>> {
        self.plugins
            .iter()
            .map(|p| {
                p.entry
                    .as_ref()
                    .map(|e| vgroup_decls(e).2)
                    .unwrap_or_default()
            })
            .collect()
    }

    fn vgroup_matches(&self, row: &Row) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        if row.secret {
            return out;
        }
        for (i, p) in self.plugins.iter().enumerate() {
            if p.ended {
                continue;
            }
            let Some(e) = p.entry.as_ref() else { continue };
            for idx in vgroup_matches(e, row) {
                out.push((i, idx));
            }
        }
        out
    }

    fn input_watches(&self, row: &Row) -> Vec<(usize, u16)> {
        let mut out = Vec::new();
        if row.secret || !self.doc {
            return out;
        }
        for (i, p) in self.plugins.iter().enumerate() {
            if p.ended {
                continue;
            }
            let Some(e) = p.entry.as_ref() else { continue };
            if !e.grants.contains(Perms::INPUT_POLICY) {
                continue;
            }
            for w in &p.watches {
                let used = e.manifest.inputs.iter().any(|r| {
                    matches!(r.on, gorca_plugin_host::package::InputOn::Watch(id) if id == w.id)
                });
                if used && watch_hits(w, row) {
                    out.push((i, w.id));
                }
            }
        }
        out
    }

    fn watches(&self, row: &Row) -> Vec<(usize, u16)> {
        let mut out = Vec::new();
        if row.secret {
            return out;
        }
        for (i, p) in self.plugins.iter().enumerate() {
            if p.ended {
                continue;
            }
            if let Some(w) = p.watches.iter().find(|w| watch_hits(w, row)) {
                out.push((i, w.id));
            }
        }
        out
    }

    fn interactive(&mut self, t0_ns: u64, wait: bool, jobs: Vec<Job>) -> Handoff {
        let n = jobs.len();
        if n == 0 {
            return Handoff::default();
        }
        if wait && let Some(f) = &self.writer_cpus {
            self.pin.enter(f);
        }
        if let Some(sps) = self.sps.clone() {
            return self.interactive_sps(&sps, t0_ns, wait, jobs);
        }
        // Progressive filling over what is left of D after the snapshot and the send.
        let spent = Duration::from_nanos(gorca_core::plugin_port::now_ns().saturating_sub(t0_ns));
        let pool = Duration::from_micros(300)
            .saturating_sub(spent)
            .saturating_sub(C_MAX * u32::try_from(n).unwrap_or(1));
        let predicted: Vec<Duration> = jobs
            .iter()
            .map(|j| {
                Duration::from_secs_f64(self.plugins.get(j.plugin).map_or(0.0, |p| p.exec_ewma))
                    .min(B2_INTERACTIVE)
            })
            .collect();
        let grants = progressive_fill(pool, B2_INTERACTIVE, &predicted, self.rotate);
        self.rotate = self.rotate.wrapping_add(1);
        // A plugin still busy with an earlier job cannot answer inside this wait, and a
        // `refinement` plugin never gates a turn: their jobs go to the background slot (they run
        // next, newest wins) and stay out of the countdown, so the turn does not wait the full
        // window for them. Their facts arrive as refinements.
        let busy: Vec<bool> = jobs
            .iter()
            .map(|j| {
                self.plugins
                    .get(j.plugin)
                    .is_some_and(|p| p.priority == Priority::Refinement)
                    || self.jobs.values().any(|i| i.plugin == j.plugin)
            })
            .collect();
        let mut djobs = Vec::with_capacity(n);
        for ((job, g), busy) in jobs.iter().zip(grants).zip(busy) {
            let grant = FuelGrant::for_time(g.max(Duration::from_micros(5)), KAPPA_PROVISIONAL)
                .with_wall(B2_INTERACTIVE);
            if let Some(mut d) = self.new_job(job.plugin, job, true, grant) {
                if busy {
                    d.interactive = false;
                }
                djobs.push(d);
            }
        }
        if djobs.is_empty() {
            return Handoff::default();
        }
        let sink: Arc<dyn ReplySink> = Arc::clone(&self.sink) as Arc<dyn ReplySink>;
        let (inter, bg): (Vec<DeriveJob>, Vec<DeriveJob>) =
            djobs.into_iter().partition(|d| d.interactive);
        if !bg.is_empty() {
            self.runner.background(bg, &sink);
        }
        let turn = Turn::starting_at(t0_ns, wait);
        let h = self.runner.interactive(&turn, inter, &sink);
        Handoff {
            asked: h.asked,
            arrived: h.arrived,
            waited_ns: u64::try_from(h.waited.as_nanos()).unwrap_or(u64::MAX),
        }
    }

    fn background(&mut self, jobs: Vec<Job>) {
        let mut djobs = Vec::with_capacity(jobs.len());
        for job in &jobs {
            let grant = FuelGrant::for_time(B1_BACKGROUND, KAPPA_PROVISIONAL);
            if let Some(d) = self.new_job(job.plugin, job, false, grant) {
                djobs.push(d);
            }
        }
        if !djobs.is_empty() {
            let sink: Arc<dyn ReplySink> = Arc::clone(&self.sink) as Arc<dyn ReplySink>;
            self.runner.background(djobs, &sink);
        }
    }

    fn cancel_third_parties(&mut self) {
        let ended: Vec<usize> = self
            .plugins
            .iter()
            .enumerate()
            .filter(|(_, p)| p.is_third_party() && !p.ended)
            .map(|(i, _)| i)
            .collect();
        if ended.is_empty() {
            return;
        }
        let ended_flags: Vec<bool> = self
            .plugins
            .iter()
            .map(ScopePlugin::is_third_party)
            .collect();
        for (i, p) in self.plugins.iter_mut().enumerate() {
            if ended_flags[i] {
                p.ended = true;
                p.masked = true;
            }
        }
        let ids: Vec<(usize, JobId)> = self
            .jobs
            .iter()
            .filter(|(_, info)| ended_flags[info.plugin])
            .map(|(id, info)| (info.plugin, *id))
            .collect();
        for (plugin, id) in ids {
            self.jobs.remove(&id);
            self.runner
                .cancel(u32::try_from(plugin).unwrap_or(u32::MAX), id);
        }
        self.synthetic
            .retain(|r| !ended_flags.get(r.plugin).copied().unwrap_or(false));
        for p in &ended {
            self.runner
                .set_warm(u32::try_from(*p).unwrap_or(u32::MAX), false);
            tracing::info!(plugin = %self.plugins[*p].meta.name, "third-party plugin ended by terminal node");
        }
    }

    fn poll(&mut self, out: &mut Vec<Reply>) {
        self.poll_inner(out, false);
    }

    fn poll_waited(&mut self, out: &mut Vec<Reply>) {
        // Only a scope with a wait set (SPS) tells waited jobs from the rest; the interim policy
        // takes everything that arrived, as before.
        self.poll_inner(out, self.sps.is_some());
    }

    fn turn_done(&mut self, admit_ns: u64, replies: u32) {
        self.pin.leave();
        if replies == 0 || self.sps.is_none() {
            return;
        }
        // Rises at once to what the last turn cost, decays by 1/16 per turn: the reserve covers
        // the tail, not the mean.
        let unit = admit_ns / (u64::from(replies) + 1);
        let fall = self.admit_unit_ns - self.admit_unit_ns / 16;
        self.admit_unit_ns = unit.max(fall);
    }

    fn outstanding(&self) -> bool {
        // A plugin in backoff keeps the writer ticking so the expiry is noticed; a stopped one
        // keeps it until the mask has been reported.
        !self.jobs.is_empty()
            || !self.synthetic.is_empty()
            || self
                .plugins
                .iter()
                .any(|p| !p.ended && p.stopped() && !p.masked)
            || self
                .plugins
                .iter()
                .any(|p| !p.ended && matches!(p.slot.state(), SlotState::Backoff { .. }))
    }
}

impl PluginScope {
    /// The replies that arrived, as core replies. With `waited_only`, only those of jobs the
    /// last handoff waited for; the others stay in the mailbox and the writer is woken again to
    /// take them in a later turn.
    fn poll_inner(&mut self, out: &mut Vec<Reply>, waited_only: bool) {
        let synthetic = std::mem::take(&mut self.synthetic);
        out.extend(
            synthetic
                .into_iter()
                .filter(|r| !self.plugins.get(r.plugin).is_some_and(|p| p.ended)),
        );
        let now = self.now();
        // A plugin that was stopped is masked at once: its facts leave the model and nothing
        // lifts the mask again in this scope.
        for (i, p) in self.plugins.iter_mut().enumerate() {
            if p.ended {
                continue;
            }
            if p.stopped() && !p.masked {
                p.masked = true;
                tracing::info!(plugin = %p.meta.name, "plugin stopped in this scope");
                out.push(Reply {
                    plugin: i,
                    t: 0,
                    targets: Vec::new(),
                    body: ReplyBody::Masked,
                });
            }
        }
        // A backoff that has run out lifts the mask; the core re-derives everything watched.
        for (i, p) in self.plugins.iter_mut().enumerate() {
            if p.ended {
                continue;
            }
            if let SlotState::Backoff { until } = p.slot.state()
                && now >= until
            {
                let _ = p.slot.event(Event::BackoffExpired, now);
                if p.masked && !p.stopped() {
                    p.masked = false;
                    tracing::info!(plugin = %p.meta.name, "plugin backoff over: unmasked");
                    out.push(Reply {
                        plugin: i,
                        t: 0,
                        targets: Vec::new(),
                        body: ReplyBody::Unmasked,
                    });
                }
            }
        }
        let replies = std::mem::take(&mut *lock(&self.sink.q));
        let mut observed: Vec<(usize, PlanInfo, ReplyTiming, u32, bool)> = Vec::new();
        let mut deferred = Vec::new();
        for (r, timing) in replies {
            let id = match &r {
                PluginReply::Done { job, .. }
                | PluginReply::Fault { job, .. }
                | PluginReply::Cancelled { job, .. } => *job,
            };
            if id == gorca_plugin_host::call::WARM_JOB {
                // A fault of a warm call: the strike machine and the mask treat it like the
                // fault of a real call; a warm call carries no facts.
                if let PluginReply::Fault {
                    plugin,
                    kind,
                    slot_epoch,
                    ..
                } = r
                    && let Some(p) = self.plugins.get_mut(plugin as usize)
                    && !p.ended
                {
                    let was_masked = p.masked;
                    let _ = p.slot.on_reply(slot_epoch, Event::Fault(kind), now);
                    tracing::warn!(plugin = %p.meta.name, ?kind, "warm call faulted");
                    let masked = Self::masked_now(p);
                    self.runner.set_warm(plugin, false);
                    if masked && !was_masked {
                        p.masked = true;
                        if let Some(e) = &p.entry {
                            e.note_masked();
                        }
                        out.push(Reply {
                            plugin: plugin as usize,
                            t: 0,
                            targets: Vec::new(),
                            body: ReplyBody::Masked,
                        });
                    }
                }
                continue;
            }
            if waited_only
                && !self
                    .jobs
                    .get(&id)
                    .is_some_and(|i| i.plan.is_some_and(|p| p.waited))
            {
                deferred.push((r, timing));
                continue;
            }
            let Some(info) = self.jobs.remove(&id) else {
                continue;
            };
            let Some(p) = self.plugins.get_mut(info.plugin) else {
                continue;
            };
            let was_masked = p.masked;
            let mut stale = false;
            // Out of fuel on an interactive grant below the per-call cap is crowding, not
            // misbehaviour (ADR-0026 section 2.4.2 step 4): no strike; the nodes go to the
            // background slice with its larger grant (the refinement path).
            let crowded = info.interactive
                && info.grant < B2_INTERACTIVE
                && matches!(
                    r,
                    PluginReply::Fault {
                        kind: gorca_plugin_host::slot::FaultKind::OutOfFuel,
                        ..
                    }
                );
            let events: smallvec_events::Events = if crowded {
                smallvec_events::Events::one(Event::Cancelled)
            } else {
                smallvec_events::Events::of(&r)
            };
            for ev in events.iter() {
                let before = p.slot.stale_replies();
                let _ = p.slot.on_reply(info.slot_epoch, *ev, now);
                stale |= p.slot.stale_replies() != before;
            }
            let body = match r {
                PluginReply::Done {
                    effects,
                    reads,
                    exec,
                    ..
                } if !stale => {
                    if let (Some(plan), Some(t)) = (info.plan, timing) {
                        observed.push((
                            info.plugin,
                            plan,
                            t,
                            u32::try_from(exec.as_micros()).unwrap_or(u32::MAX),
                            !effects.is_empty(),
                        ));
                    }
                    tracing::debug!(
                        plugin = %p.meta.name,
                        exec_us = u64::try_from(exec.as_micros()).unwrap_or(u64::MAX),
                        grant_us = u64::try_from(info.grant.as_micros()).unwrap_or(u64::MAX),
                        "plugin call"
                    );
                    p.exec_ewma = 0.8 * p.exec_ewma + 0.2 * exec.as_secs_f64();
                    let extents = extents_of(&effects);
                    let vacts = vacts_of(&effects, p);
                    let groups = groups_of(&effects, p);
                    let (hides, hides_unsupported) = hides_of(&effects);
                    let effects = effects_of(effects, &p.meta.name);
                    ReplyBody::Done {
                        effects,
                        hides,
                        hides_unsupported,
                        extents,
                        vacts,
                        groups,
                        reads: reads.nodes,
                        overflow: reads.overflow,
                        exec_us: u32::try_from(exec.as_micros()).unwrap_or(u32::MAX).max(1),
                    }
                }
                // A reply of a dead incarnation or a displaced job: its nodes run again.
                PluginReply::Done { .. } | PluginReply::Cancelled { .. } => ReplyBody::Failed {
                    requeue: true,
                    fault: false,
                },
                PluginReply::Fault { .. } if crowded => {
                    tracing::debug!(plugin = %p.meta.name, "interactive grant too small: refine in the background");
                    ReplyBody::Failed {
                        requeue: true,
                        fault: false,
                    }
                }
                PluginReply::Fault { kind, .. } => {
                    tracing::warn!(plugin = %p.meta.name, ?kind, "plugin call faulted");
                    ReplyBody::Failed {
                        requeue: false,
                        fault: true,
                    }
                }
            };
            let masked = Self::masked_now(p);
            // Warming is allowed only while the plugin is unmasked, in `Ready`, and its call
            // returned normally.
            self.runner.set_warm(
                u32::try_from(info.plugin).unwrap_or(u32::MAX),
                !masked && matches!(body, ReplyBody::Done { .. }),
            );
            out.push(Reply {
                plugin: info.plugin,
                t: info.t,
                targets: info.targets,
                body,
            });
            if masked && !was_masked {
                p.masked = true;
                if let Some(e) = &p.entry {
                    e.note_masked();
                }
                tracing::warn!(plugin = %p.meta.name, state = ?p.slot.state(), "plugin masked");
                out.push(Reply {
                    plugin: info.plugin,
                    t: 0,
                    targets: Vec::new(),
                    body: ReplyBody::Masked,
                });
            } else if !masked && was_masked {
                p.masked = false;
                out.push(Reply {
                    plugin: info.plugin,
                    t: 0,
                    targets: Vec::new(),
                    body: ReplyBody::Unmasked,
                });
            }
        }
        if !deferred.is_empty() {
            lock(&self.sink.q).extend(deferred);
            // They were posted before this drain: nothing else will wake the writer for them.
            (self.sink.wake)();
        }
        // What the replies taught the scheduler (ADR-0026 section 2.4.7.6) is handed over off the
        // admission path: a waited poll only queues it; the next poll that is not a waited one
        // (the writer's background step) feeds the scheduler, or the next plan does.
        self.pending_obs.extend(observed);
        if !waited_only {
            self.flush_obs();
        }
    }

    /// Feed the queued observations to the scheduler: start latency (hot or cold), guest time,
    /// response time against the hold, usefulness.
    fn flush_obs(&mut self) {
        if self.pending_obs.is_empty() {
            return;
        }
        let observed = std::mem::take(&mut self.pending_obs);
        let (turn_now, last_end) = (self.turn_seq, self.last_end_ns);
        if let Some(sps) = &self.sps {
            let mut s = lock(&sps.sched);
            for (plugin, plan, t, exec_us, useful) in observed {
                tracing::debug!(
                    plugin,
                    cold = t.cold,
                    plan_to_send_us = t.sent_ns.saturating_sub(plan.sent_ns) / 1000,
                    start_us = u64::try_from(t.start.as_micros()).unwrap_or(u64::MAX),
                    exec_us,
                    pickup_to_reply_us = t.at_ns.saturating_sub(t.picked_ns) / 1000,
                    resp_us = t.at_ns.saturating_sub(plan.sent_ns) / 1000,
                    hold_us = plan.a.hold_us,
                    deadline_us = plan.a.deadline_us,
                    waited = plan.waited,
                    reserve_us = plan.reserve_us,
                    spent_us = plan.spent_us,
                    arrive_rel_t0_us = t.at_ns.saturating_sub(plan.t0_ns) / 1000,
                    clamp_rel_t0_us = plan.clamp_ns.saturating_sub(plan.t0_ns) / 1000,
                    wait_ended_rel_t0_us = if plan.turn_seq == turn_now {
                        last_end.saturating_sub(plan.t0_ns) / 1000
                    } else {
                        0
                    },
                    sent_rel_t0_us = t.sent_ns.saturating_sub(plan.t0_ns) / 1000,
                    "sps reply"
                );
                s.observe(&Observation {
                    pid: plugin,
                    state: if t.cold { Start::Cold } else { Start::Hot },
                    start_us: u32::try_from(t.start.as_micros()).unwrap_or(u32::MAX),
                    exec_us,
                    // From the job's own hand-off to the actor: the holds count from the moment
                    // the waited jobs are out, so this is never smaller than what a hold sees.
                    resp_us: u32::try_from(t.at_ns.saturating_sub(t.sent_ns) / 1000)
                        .unwrap_or(u32::MAX),
                    assignment: &plan.a,
                    waited: plan.waited,
                    useful,
                });
            }
        }
    }
}

impl Drop for PluginScope {
    fn drop(&mut self) {
        self.runner.shutdown();
        // `GORCA_SCHED_LOG=<path>`: the input log of the scheduler (numbers only, ADR-0026
        // SPS-6), appended when the scope closes. A diagnostic: it writes one small file on the
        // closing writer.
        if let (Some(path), Some(sps)) = (&self.sched_log, &self.sps)
            && let Ok(s) = sps.sched.lock()
            && let Some(ring) = s.recorded()
        {
            use std::io::Write as _;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(
                    f,
                    "# scope plugins={} entries={}",
                    self.plugins.len(),
                    ring.total()
                );
                let _ = f.write_all(ring.to_text().as_bytes());
            }
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::disallowed_methods,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::single_match,
    clippy::needless_pass_by_value,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]
mod tests {
    use super::*;

    /// A tracing writer that keeps everything written to it.
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            lock(&self.0).extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = Capture;
        fn make_writer(&'a self) -> Capture {
            self.clone()
        }
    }

    fn hybrid() -> gorca_rt::topology::Placement {
        gorca_rt::topology::Placement {
            fast: vec![0, 1, 2, 3, 4, 5],
            wide: (0..14).collect(),
            bulk: Some((6..14).collect()),
        }
    }

    #[test]
    fn capped_masks_leave_a_p_core_for_the_writer_and_never_use_low_power_cores() {
        let p = hybrid();
        let bg = [false, false, false, false, false, false, false, true];
        let m = Shape::default().worker_masks(&p, &bg);
        assert_eq!(m.len(), 8);
        // Five waited-for workers on the P cores (6 - 1), the rest on P and E.
        assert_eq!(
            m.iter()
                .filter(|x| x.as_deref() == Some(&p.fast[..]))
                .count(),
            5
        );
        assert_eq!(m[5].as_deref(), Some(&p.wide[..]));
        assert_eq!(m[6].as_deref(), Some(&p.wide[..]));
        // A background worker goes to the E cores.
        assert_eq!(m[7], p.bulk);
        for mask in m.iter().flatten() {
            assert!(mask.iter().all(|c| *c < 14), "no low-power core: {mask:?}");
        }
        assert_eq!(Shape::default().writer_mask(&p), None);
        assert_eq!(Shape::of(3).writer_mask(&p), Some(p.wide.clone()));
        assert_eq!(Shape::of(4).writer_mask(&p), Some(p.fast.clone()));
    }

    #[test]
    fn strict_and_wide_shapes() {
        let p = hybrid();
        let bg = [false, true];
        let strict = Shape::of(1).worker_masks(&p, &bg);
        assert_eq!(strict[0].as_deref(), Some(&p.fast[..]));
        let wide = Shape::of(2).worker_masks(&p, &bg);
        assert_eq!(wide[0].as_deref(), Some(&p.wide[..]));
        // No E cores: background workers stay unrestricted.
        let none = gorca_rt::topology::Placement { bulk: None, ..p };
        assert_eq!(Shape::of(2).worker_masks(&none, &bg)[1], None);
    }

    #[test]
    fn placement_policy_parses_and_defaults_to_auto() {
        assert_eq!(PlacementPolicy::default(), PlacementPolicy::Auto);
        assert_eq!(PlacementPolicy::parse(" Off "), Some(PlacementPolicy::Off));
        assert_eq!(PlacementPolicy::parse("auto"), Some(PlacementPolicy::Auto));
        assert_eq!(PlacementPolicy::parse("pin"), None);
    }

    #[test]
    fn no_plugin_derived_text_reaches_a_log() {
        let cap = Capture::default();
        let sub = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(cap.clone())
            .finish();
        let secret = "hunter2-the-message-text";
        tracing::subscriber::with_default(sub, || {
            let out = effects_of(
                vec![
                    Effect::Assert {
                        target: Target::Node(3),
                        group: 1,
                        layer: 0,
                        value: Value::Text(secret.to_owned()),
                    },
                    Effect::Assert {
                        target: Target::Node(3),
                        group: 0,
                        layer: 0,
                        value: Value::Code(5),
                    },
                    Effect::Log(2, secret.to_owned()),
                ],
                "gorca.test",
            );
            assert_eq!(out.len(), 2);
        });
        let log = String::from_utf8(lock(&cap.0).clone()).unwrap();
        assert!(
            log.contains("plugin fact"),
            "the fact line is logged: {log}"
        );
        assert!(log.contains("text(len=24)"), "{log}");
        assert!(log.contains("code(5)"), "{log}");
        assert!(log.contains("text_len=24"), "{log}");
        assert!(
            !log.contains(secret),
            "plugin text leaked into a log: {log}"
        );
        assert!(!log.contains("hunter2"), "{log}");
    }

    /// `facts.hide` / `facts.unhide` reach the W facts lane in call order for node targets;
    /// selector targets wait for the same resolution as `facts.assert`.
    #[test]
    fn hide_effects_keep_call_order_and_skip_selector_targets() {
        let (hides, unsupported) = hides_of(&[
            Effect::Hide {
                target: Target::Node(4),
                hide: true,
            },
            Effect::Hide {
                target: Target::Selector(2),
                hide: true,
            },
            Effect::Assert {
                target: Target::Node(4),
                group: 1,
                layer: 0,
                value: Value::Code(5),
            },
            Effect::Hide {
                target: Target::Node(4),
                hide: false,
            },
            Effect::Hide {
                target: Target::Selector(3),
                hide: false,
            },
        ]);
        assert_eq!(
            hides,
            vec![
                HideEffect {
                    node: 4,
                    hide: true,
                },
                HideEffect {
                    node: 4,
                    hide: false,
                },
            ]
        );
        assert_eq!(
            unsupported, 2,
            "selector hides are counted, not silently lost"
        );
    }

    /// The compiled-in pin list must parse with no skipped line: a hand edit that breaks one
    /// line would otherwise make a first-party plugin silently `NotPinned`.
    #[test]
    fn the_compiled_in_pin_list_has_no_malformed_line() {
        let r = gorca_plugin_host::package::parse_pins_checked(PINS_TEXT);
        assert!(r.format_ok, "pins.txt must start with the v2 format line");
        assert!(
            r.bad_lines.is_empty(),
            "malformed pin lines: {:?}",
            r.bad_lines
        );
        assert!(!r.pins.is_empty());
        // The test itself catches a malformed line.
        let h = "ab".repeat(32);
        let bad = gorca_plugin_host::package::parse_pins_checked(&format!(
            "# gorca-pins v2\ngorca.a {h}\ngorca.b {}\ngorca.c\n",
            &h[..63]
        ));
        assert_eq!(bad.bad_lines, vec![3, 4]);
        assert_eq!(bad.pins.len(), 1);
    }

    #[test]
    fn progressive_filling_serves_cheap_plugins_first_and_is_fair() {
        let us = Duration::from_micros;
        // Pool 200 us, three plugins predicted 10, 10 and 300 (capped to 200).
        let g = progressive_fill(us(200), us(200), &[us(10), us(10), us(200)], 0);
        assert_eq!(g.len(), 3);
        // The sum of what the predictions will use never exceeds the pool.
        assert!(g[0] >= us(10) && g[1] >= us(10));
        // The expensive one gets what the cheap ones leave: more than an equal third.
        assert!(g[2] > us(66));
        assert!(g.iter().all(|x| *x <= us(200)));
        // A single plugin gets min(cap, pool).
        assert_eq!(
            progressive_fill(us(150), us(200), &[us(5)], 0),
            vec![us(150)]
        );
        assert!(progressive_fill(us(0), us(200), &[], 0).is_empty());
    }

    #[test]
    fn equal_predictions_get_equal_grants_whatever_the_rotation() {
        let us = Duration::from_micros;
        let pred = [us(100), us(100), us(100)];
        for rot in 0..6 {
            let g = progressive_fill(us(90), us(200), &pred, rot);
            assert!(g.iter().all(|x| *x == g[0]), "rotation {rot}: {g:?}");
            assert!(g.iter().map(Duration::as_micros).sum::<u128>() <= 90);
        }
    }

    // ---- C-1: a backed-off plugin is served again when the backoff is over -------------------

    /// Faults while `fails` is positive, then answers with a name fact.
    struct Flaky {
        fails: Arc<std::sync::atomic::AtomicU32>,
    }

    impl Exec for Flaky {
        fn run(&mut self, job: &DeriveJob) -> PluginReply {
            use std::sync::atomic::Ordering::Relaxed;
            if self.fails.load(Relaxed) > 0 {
                self.fails.fetch_sub(1, Relaxed);
                return PluginReply::Fault {
                    plugin: job.plugin,
                    job: job.job,
                    slot_epoch: job.slot_epoch,
                    kind: gorca_plugin_host::slot::FaultKind::Trap,
                    exec: Duration::ZERO,
                };
            }
            let nodes: Vec<u32> = job.nodes.iter().map(|d| d.index).collect();
            PluginReply::Done {
                plugin: job.plugin,
                job: job.job,
                slot_epoch: job.slot_epoch,
                effects: nodes
                    .iter()
                    .map(|n| Effect::Assert {
                        target: Target::Node(*n),
                        group: 1,
                        layer: 0,
                        value: Value::Text("after backoff".to_owned()),
                    })
                    .collect(),
                reads: ReadSet {
                    nodes,
                    overflow: false,
                },
                exec: Duration::ZERO,
                queued: Duration::ZERO,
                fuel_used: 0,
                wall_overrun: false,
            }
        }
        fn reset(&mut self) {}
    }

    #[test]
    fn a_plugin_in_backoff_gets_jobs_again_when_the_backoff_is_over() {
        let fails = Arc::new(std::sync::atomic::AtomicU32::new(3));
        let f2 = Arc::clone(&fails);
        let execs: Vec<(u32, Box<dyn Exec>)> = vec![(
            0,
            Box::new(Flaky {
                fails: Arc::clone(&fails),
            }),
        )];
        let maker: Box<dyn Fn(u32) -> Option<Box<dyn Exec>> + Send + Sync> = Box::new(move |_| {
            Some(Box::new(Flaky {
                fails: Arc::clone(&f2),
            }) as Box<dyn Exec>)
        });
        let runner = ActorRunner::new(execs, maker, ActorConfig::default()).unwrap();
        let plugin = ScopePlugin::new(
            PluginMeta {
                name: Arc::from("p0"),
                tier: PluginTier::FirstParty,
            },
            vec![Watch {
                id: 1,
                tag: None,
                class: Some("w".into()),
                aria_role: None,
                role: None,
                accessible_id: None,
            }],
        );
        let scope = PluginScope::from_parts(runner, vec![plugin], Arc::new(|| {}));
        let skew = Arc::clone(&scope.skew);
        let mut bridge = PluginBridge::new(
            Box::new(scope),
            Arc::new(Governor::default()),
            ScopeSpec::default(),
        );
        let tree = One;
        let row = |v: usize| Row {
            name: Some(Arc::from(format!("v{v}"))),
            class: Some(Arc::from("w")),
            ..Row::default()
        };
        let run_until_idle = |b: &mut PluginBridge| {
            let mut ops = Vec::new();
            for _ in 0..60 {
                b.background(&tree);
                ops.extend(b.take_ops());
                std::thread::sleep(Duration::from_millis(1));
            }
            ops
        };
        // Three faults in a window: the slot backs off and the plugin is masked.
        let mut ops = Vec::new();
        for turn in 0..3 {
            bridge.begin_turn();
            bridge.upsert(1, row(turn));
            ops.extend(run_until_idle(&mut bridge));
        }
        bridge.begin_turn();
        bridge.upsert(1, row(9));
        ops.extend(run_until_idle(&mut bridge));
        assert!(
            ops.iter().any(|o| matches!(o, FactOp::Mask { .. })),
            "masked after three faults: {ops:?}"
        );
        assert_eq!(bridge.live_len(), 0);
        // The writer keeps ticking while the backoff runs (it is outstanding work).
        assert!(bridge.has_work());
        // Backoff over (the first level is 30 s): the plugin is unmasked and serves the node again.
        skew.store(31_000_000_000, std::sync::atomic::Ordering::Relaxed);
        bridge.begin_turn();
        bridge.upsert(1, row(10));
        let mut seen = Vec::new();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !seen.iter().any(|o| matches!(o, FactOp::Patch { .. })) {
            bridge.background(&tree);
            seen.extend(bridge.take_ops());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            seen.iter().any(|o| matches!(o, FactOp::Unmask { .. })),
            "unmasked: {seen:?}"
        );
        assert!(
            seen.iter().any(|o| matches!(o, FactOp::Patch { .. })),
            "served again: {seen:?}"
        );
    }

    // ---- starvation (bake-off finding: a still-running slot must not skip a plugin) ----------

    use gorca_core::plugin_port::{FactOp, PluginBridge, Tree};
    use gorca_plugin_host::instance::ReadSet;

    /// Spins for `work`, then asserts a name fact "<id>:<name of the target>".
    struct Spin {
        id: usize,
        work: Duration,
    }

    impl Exec for Spin {
        fn run(&mut self, job: &DeriveJob) -> PluginReply {
            let t = Instant::now();
            while t.elapsed() < self.work {
                std::hint::spin_loop();
            }
            let mut effects = Vec::new();
            let mut nodes = Vec::new();
            for d in &job.nodes {
                nodes.push(d.index);
                let name = job.view.name(d.index).unwrap_or_default();
                effects.push(Effect::Assert {
                    target: Target::Node(d.index),
                    group: 1,
                    layer: 0,
                    value: Value::Text(format!("p{}:{name}", self.id)),
                });
            }
            PluginReply::Done {
                plugin: job.plugin,
                job: job.job,
                slot_epoch: job.slot_epoch,
                effects,
                reads: ReadSet {
                    nodes,
                    overflow: false,
                },
                exec: t.elapsed(),
                queued: job.queued_at.elapsed(),
                fuel_used: 0,
                wall_overrun: false,
            }
        }
        fn reset(&mut self) {}
    }

    struct One;
    impl Tree for One {
        fn parent(&self, _n: u32) -> Option<u32> {
            None
        }
        fn children(&self, _n: u32) -> Vec<u32> {
            Vec::new()
        }
    }

    /// Ten plugins on one watched node, one of them slower. Every turn changes the node (a new
    /// focus content) and asks for an interactive derivation, 2 ms apart (a fast typist).
    /// Facts-at-first-utterance is the share of turns whose fact was admitted by the end of that
    /// turn's bounded wait; whatever missed it must arrive as a refinement within a bound.
    #[test]
    fn ten_plugins_one_slower_none_starves() {
        const N: usize = 10;
        const TURNS: usize = 250;
        let works: Vec<Duration> = (0..N)
            .map(|i| {
                if i == 7 {
                    Duration::from_micros(260)
                } else {
                    Duration::from_micros(20)
                }
            })
            .collect();
        let execs: Vec<(u32, Box<dyn Exec>)> = works
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let e: Box<dyn Exec> = Box::new(Spin { id: i, work: *w });
                (u32::try_from(i).unwrap(), e)
            })
            .collect();
        let works2 = works.clone();
        let maker: Box<dyn Fn(u32) -> Option<Box<dyn Exec>> + Send + Sync> = Box::new(move |i| {
            let e: Box<dyn Exec> = Box::new(Spin {
                id: i as usize,
                work: *works2.get(i as usize)?,
            });
            Some(e)
        });
        let runner = ActorRunner::new(execs, maker, ActorConfig::default()).unwrap();
        let watch = Watch {
            id: 1,
            tag: None,
            class: Some("w".into()),
            aria_role: None,
            role: None,
            accessible_id: None,
        };
        let plugins: Vec<ScopePlugin> = (0..N)
            .map(|i| {
                ScopePlugin::new(
                    PluginMeta {
                        name: Arc::from(format!("p{i}")),
                        tier: PluginTier::FirstParty,
                    },
                    vec![watch.clone()],
                )
            })
            .collect();
        let scope = PluginScope::from_parts(runner, plugins, Arc::new(|| {}));
        let mut bridge = PluginBridge::new(
            Box::new(scope),
            Arc::new(Governor::default()),
            ScopeSpec::default(),
        );
        let row = |v: usize| Row {
            name: Some(Arc::from(format!("v{v}"))),
            class: Some(Arc::from("w")),
            ..Row::default()
        };
        // first_ok[i] counts turns whose fact for plugin i was in by the end of the wait; lag
        // collects, for the others, how long the refinement took.
        let mut first_ok = [0usize; N];
        let mut lag_us: Vec<u128> = Vec::new();
        let mut seen = vec![vec![None::<Instant>; TURNS]; N];
        let tree = One;
        let apply = |ops: Vec<FactOp>, at: Instant, seen: &mut Vec<Vec<Option<Instant>>>| {
            for op in ops {
                if let FactOp::Patch {
                    plugin,
                    write: gorca_fuse::Write::Val(gorca_fuse::Val::Name(n)),
                    ..
                } = op
                    && let Some((p, v)) = n.split_once(':')
                    && let (Ok(pi), Some(vi)) = (
                        p.trim_start_matches('p').parse::<usize>(),
                        v.trim_start_matches('v').parse::<usize>().ok(),
                    )
                    && plugin.starts_with('p')
                    && vi < TURNS
                    && seen[pi][vi].is_none()
                {
                    seen[pi][vi] = Some(at);
                }
            }
        };
        let mut starts = Vec::with_capacity(TURNS);
        let t_begin = Instant::now();
        for turn in 0..TURNS {
            let target = t_begin + Duration::from_millis(2) * u32::try_from(turn).unwrap();
            // Drain refinements until the turn starts.
            while Instant::now() < target {
                bridge.background(&tree);
                apply(bridge.take_ops(), Instant::now(), &mut seen);
                std::thread::sleep(Duration::from_micros(100));
            }
            let t0 = Instant::now();
            starts.push(t0);
            bridge.begin_turn();
            bridge.upsert(1, row(turn));
            bridge.interactive(&[1], &tree, gorca_core::plugin_port::now_ns());
            apply(bridge.take_ops(), Instant::now(), &mut seen);
        }
        // Let the stragglers finish.
        let end = Instant::now() + Duration::from_millis(500);
        while Instant::now() < end && bridge.has_work() {
            bridge.background(&tree);
            apply(bridge.take_ops(), Instant::now(), &mut seen);
            std::thread::sleep(Duration::from_micros(200));
        }
        for i in 0..N {
            for (turn, t0) in starts.iter().enumerate() {
                match seen[i][turn] {
                    Some(at) => {
                        let lag = at.saturating_duration_since(*t0);
                        if lag <= Duration::from_micros(600) {
                            first_ok[i] += 1;
                        } else {
                            lag_us.push(lag.as_micros());
                        }
                    }
                    // Superseded by a newer turn before it ran is fine (latest wins), but a
                    // plugin that never delivered anything is starved.
                    None => {}
                }
            }
        }
        let delivered: Vec<usize> = (0..N)
            .map(|i| seen[i].iter().filter(|s| s.is_some()).count())
            .collect();
        eprintln!(
            "first-utterance share per plugin: {:?}",
            first_ok
                .iter()
                .map(|c| *c as f64 / TURNS as f64)
                .collect::<Vec<_>>()
        );
        eprintln!(
            "delivered per plugin: {delivered:?}; late lags (us) max {:?}",
            lag_us.iter().max()
        );
        // The gate needs a quiet host (local-project-instructions.md: label the conditions, never delete a failing
        // number). On a loaded one the wake latency of ten parked threads dominates, so only the
        // no-starvation properties below are asserted and the run is labelled.
        let load1: f64 = std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse().ok()))
            .unwrap_or(0.0);
        let cores = std::thread::available_parallelism().map_or(1, usize::from) as f64;
        // The first-utterance share is a gate of an optimised build on a quiet host.
        let quiet = load1 < cores / 4.0 && !cfg!(debug_assertions);
        eprintln!(
            "host load1 {load1:.1} on {cores} cores: quiet_violated={}",
            !quiet
        );
        for i in (0..N).filter(|i| *i != 7) {
            let share = first_ok[i] as f64 / TURNS as f64;
            if quiet {
                // Every benign plugin: at least 97% of turns with the fact in by the end of the
                // wait (600 us: the 0.3 ms deadline plus the wake slack).
                assert!(share >= 0.97, "plugin {i} first-utterance {share:.3}");
            }
            // A loaded host: the share is printed, never asserted (it measures the scheduler).
        }
        // The slower one is never starved: its newest job always runs next, so it delivers for
        // nearly every turn (a job superseded by a newer one is replaced by that one's fact),
        // and no refinement waits unboundedly.
        assert!(
            delivered[7] as f64 / TURNS as f64 >= if load1 < cores { 0.8 } else { 0.4 },
            "slow plugin delivered {} of {TURNS}",
            delivered[7]
        );
        assert!(
            load1 >= cores || lag_us.iter().all(|l| *l < 50_000),
            "a refinement took {:?} us",
            lag_us.iter().max()
        );
    }

    // ---- SPS (ADR-0026 section 2.4.7) --------------------------------------------------------

    /// Records the content of every job it is given, answers with a name fact after `delay`.
    struct Rec {
        seen: Arc<Mutex<Vec<String>>>,
        delay: Duration,
    }

    impl Exec for Rec {
        fn run(&mut self, job: &DeriveJob) -> PluginReply {
            // Everything the plugin side is told about the job, except its ids and clocks.
            lock(&self.seen).push(format!(
                "p{} inter={} epoch={} nodes={:?} fuel={} time={:?} wall={:?}",
                job.plugin,
                job.interactive,
                job.epoch,
                job.nodes,
                job.grant.units,
                job.grant.time,
                job.grant.wall
            ));
            if !self.delay.is_zero() {
                std::thread::sleep(self.delay);
            }
            let nodes: Vec<u32> = job.nodes.iter().map(|d| d.index).collect();
            PluginReply::Done {
                plugin: job.plugin,
                job: job.job,
                slot_epoch: job.slot_epoch,
                effects: nodes
                    .iter()
                    .map(|n| Effect::Assert {
                        target: Target::Node(*n),
                        group: 1,
                        layer: 0,
                        value: Value::Text("fact".to_owned()),
                    })
                    .collect(),
                reads: ReadSet {
                    nodes,
                    overflow: false,
                },
                exec: self.delay.max(Duration::from_micros(1)),
                queued: Duration::ZERO,
                fuel_used: 0,
                wall_overrun: false,
            }
        }
        fn reset(&mut self) {}
    }

    fn sps_scope(
        recs: Vec<(Duration, Priority, TrustTier)>,
        seen: &Arc<Mutex<Vec<String>>>,
    ) -> (PluginScope, Arc<Sps>) {
        let execs: Vec<(u32, Box<dyn Exec>)> = recs
            .iter()
            .enumerate()
            .map(|(i, (d, _, _))| {
                (
                    i as u32,
                    Box::new(Rec {
                        seen: Arc::clone(seen),
                        delay: *d,
                    }) as Box<dyn Exec>,
                )
            })
            .collect();
        let runner = ActorRunner::new(
            execs,
            Box::new(|_| None),
            ActorConfig {
                lost_after: Duration::from_secs(10),
                ..ActorConfig::default()
            },
        )
        .unwrap();
        let plugins: Vec<ScopePlugin> = recs
            .iter()
            .enumerate()
            .map(|(i, (_, p, t))| {
                ScopePlugin::new(
                    PluginMeta {
                        name: Arc::from(format!("p{i}")),
                        tier: core_tier(*t),
                    },
                    vec![Watch {
                        id: 1,
                        tag: None,
                        class: Some("w".into()),
                        aria_role: None,
                        role: None,
                        accessible_id: None,
                    }],
                )
                .with_priority(*p)
            })
            .collect();
        let labels: Vec<(Label, Tier)> = recs
            .iter()
            .map(|(_, p, t)| (label_of(*p), tier_of(*t)))
            .collect();
        let sps = Arc::new(Sps {
            sched: Mutex::new(Scheduler::new(&labels, SchedParams::default())),
        });
        (
            PluginScope::from_parts_sps(
                runner,
                plugins,
                Arc::new(|| {}),
                Some(Arc::clone(&sps)),
                true,
            ),
            sps,
        )
    }

    fn w_row(v: usize) -> Row {
        Row {
            name: Some(Arc::from(format!("v{v}"))),
            class: Some(Arc::from("w")),
            ..Row::default()
        }
    }

    #[test]
    fn key_class_ignores_releases_and_modifiers_and_sorts_the_rest() {
        use gorca_input_api::{KeyEvent, Modifiers};
        let ev = |keysym: u32, unichar: u32, modifiers: Modifiers, pressed: bool| KeyEvent {
            keycode: 0,
            keysym,
            unichar,
            modifiers,
            pressed,
        };
        let none = Modifiers::empty();
        assert_eq!(key_class(&ev(0xff09, 0, none, true)), Some(KeyClass::Tab));
        assert_eq!(key_class(&ev(0xff09, 0, none, false)), None, "release");
        assert_eq!(key_class(&ev(0xffe1, 0, none, true)), None, "Shift_L");
        assert_eq!(key_class(&ev(0xffe5, 0, none, true)), None, "Caps_Lock");
        assert_eq!(key_class(&ev(0xff0d, 0, none, true)), Some(KeyClass::Enter));
        assert_eq!(key_class(&ev(0xff54, 0, none, true)), Some(KeyClass::Nav));
        assert_eq!(key_class(&ev(0x61, 0x61, none, true)), Some(KeyClass::Type));
        assert_eq!(
            key_class(&ev(0x61, 0x61, Modifiers::CONTROL, true)),
            Some(KeyClass::Other),
            "a chord is a command, not text"
        );
        assert_eq!(key_class(&ev(0xff1b, 0, none, true)), Some(KeyClass::Other));
    }

    #[test]
    fn the_message_is_the_same_in_and_out_of_the_wait_set() {
        // SPS-8: a plugin cannot tell from the job whether the writer waits for it. Two scopes
        // with the same plugins; in one the writer may wait (the first of its keypress path), in
        // the other the governor refuses (the path already waited), so nothing is waited for.
        let run = |gov: Arc<Governor>, another_writer_waited_first: bool| {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let (scope, _) = sps_scope(
                vec![
                    (Duration::ZERO, Priority::Interactive, TrustTier::FirstParty),
                    (
                        Duration::ZERO,
                        Priority::Unlabelled,
                        TrustTier::TrustedThirdParty,
                    ),
                ],
                &seen,
            );
            let gov2 = Arc::clone(&gov);
            let mut b = PluginBridge::new(Box::new(scope), gov, ScopeSpec::default());
            b.begin_turn();
            b.upsert(1, w_row(1));
            let t0 = gorca_core::plugin_port::now_ns();
            if another_writer_waited_first {
                // The governor has just granted a wait to another writer of this keypress path
                // (same start instant): this one is refused.
                assert!(gov2.claim(t0));
            }
            b.interactive(&[1], &One, t0);
            let end = Instant::now() + Duration::from_secs(3);
            while Instant::now() < end && lock(&seen).len() < 2 {
                b.background(&One);
                std::thread::sleep(Duration::from_millis(1));
            }
            let mut v = lock(&seen).clone();
            v.sort();
            (v, b.stats())
        };
        let (waited, st_a) = run(Arc::new(Governor::default()), false);
        let (unwaited, st_b) = run(Arc::new(Governor::default()), true);
        assert_eq!(st_a.waited, 1);
        assert_eq!(st_b.no_wait, 1, "the second path did not wait");
        assert_eq!(waited.len(), 2);
        assert_eq!(waited, unwaited, "SPS-8: identical messages");
    }

    #[test]
    fn a_refinement_plugin_is_dispatched_in_the_turn_and_never_waited_for() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (scope, sps) = sps_scope(
            vec![
                (Duration::ZERO, Priority::Interactive, TrustTier::FirstParty),
                (
                    Duration::from_millis(60),
                    Priority::Refinement,
                    TrustTier::FirstParty,
                ),
            ],
            &seen,
        );
        let mut b = PluginBridge::new(
            Box::new(scope),
            Arc::new(Governor::default()),
            ScopeSpec::default(),
        );
        b.begin_turn();
        b.upsert(1, w_row(1));
        let t0 = gorca_core::plugin_port::now_ns();
        b.interactive(&[1], &One, t0);
        let took = Duration::from_nanos(gorca_core::plugin_port::now_ns() - t0);
        assert!(
            took < Duration::from_millis(30),
            "waited {took:?} for a refinement plugin"
        );
        let st = b.stats();
        // The refinement plugin is never in the wait set. (A debug build can spend the whole
        // window before the send, then nobody is waited for.)
        assert!(
            st.handoff_asked <= 1,
            "only the interactive plugin may be in the wait set: {st:?}"
        );
        // Its facts arrive later, as a refinement.
        let mut got = Vec::new();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && b.live_len() < 2 {
            b.background(&One);
            got.extend(b.take_ops());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(b.live_len(), 2, "both plugins derived the row in the end");
        // It was never given a hot place or counted toward the pre-wake.
        let s = lock(&sps.sched);
        assert_eq!(s.armed_mask(0), 0);
        assert!(s.stats(1).is_some());
    }

    #[test]
    fn replies_teach_the_scheduler_their_start_and_exec_times() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (scope, sps) = sps_scope(
            vec![(
                Duration::from_micros(50),
                Priority::Interactive,
                TrustTier::FirstParty,
            )],
            &seen,
        );
        let mut b = PluginBridge::new(
            Box::new(scope),
            Arc::new(Governor::default()),
            ScopeSpec::default(),
        );
        for i in 0..12 {
            b.begin_turn();
            b.upsert(1, w_row(i));
            b.interactive(&[1], &One, gorca_core::plugin_port::now_ns());
            let end = Instant::now() + Duration::from_secs(2);
            while Instant::now() < end && b.has_work() {
                b.background(&One);
                let _ = b.take_ops();
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let s = lock(&sps.sched);
        let sum = s.summary(0).unwrap();
        assert!(sum.replies >= 8, "{sum:?}");
        assert!(sum.exec_p50_us >= 50, "{sum:?}");
        assert_eq!(s.fallback(), None);
    }

    #[test]
    fn a_fault_of_a_warm_call_strikes_the_slot_like_a_real_fault() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (mut scope, _sps) = sps_scope(
            vec![(
                Duration::from_micros(50),
                Priority::Interactive,
                TrustTier::FirstParty,
            )],
            &seen,
        );
        let mut out = Vec::new();
        // Three faults in a window back the slot off and mask the plugin (as for real calls);
        // each strike moves the slot epoch, so each report carries the current one.
        for _ in 0..3 {
            let slot_epoch = scope.plugins[0].slot.slot_epoch();
            scope.sink.send(PluginReply::Fault {
                plugin: 0,
                job: gorca_plugin_host::call::WARM_JOB,
                slot_epoch,
                kind: gorca_plugin_host::slot::FaultKind::Trap,
                exec: Duration::ZERO,
            });
            scope.poll(&mut out);
        }
        assert!(
            out.iter().any(|r| matches!(r.body, ReplyBody::Masked)),
            "the plugin is masked"
        );
        assert!(
            !out.iter().any(|r| matches!(r.body, ReplyBody::Done { .. })),
            "a warm call carries no facts"
        );
        assert!(scope.plugins[0].masked);
    }

    /// Counts the DP-1 hook calls.
    #[derive(Debug, Default)]
    struct CountingHook(std::sync::atomic::AtomicU64);

    impl IdleStateHook for CountingHook {
        fn plugins_active(&self, _now_ns: u64) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[test]
    fn a_key_down_arms_workers_under_sps_and_calls_the_idle_hook_point() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (scope, sps) = sps_scope(
            vec![
                (Duration::ZERO, Priority::Interactive, TrustTier::FirstParty),
                (Duration::ZERO, Priority::Refinement, TrustTier::FirstParty),
            ],
            &seen,
        );
        let pw = Prewake::default();
        // No hook set: the default is DP-1 option (a), no lease, nothing called.
        pw.register(scope.runner.prewake_handle(), Some(Arc::clone(&sps)));
        pw.key_down_class(KeyClass::Nav);
        let hook = Arc::new(CountingHook::default());
        assert!(pw.set_idle_hook(hook.clone()));
        assert!(!pw.set_idle_hook(hook.clone()), "set once");
        std::thread::sleep(Duration::from_millis(1));
        pw.key_down_class(KeyClass::Nav);
        assert_eq!(hook.0.load(std::sync::atomic::Ordering::Relaxed), 1);
        let armed = lock(&sps.sched).armed_mask(gorca_rt::process::monotonic_ns() / 1000);
        assert_eq!(
            armed, 0b01,
            "only the interactive plugin, never the refinement one"
        );
        // A typing key learns to wake nothing: many of them, no more hook calls.
        for _ in 0..80 {
            pw.key_down_class(KeyClass::Type);
        }
        let before = hook.0.load(std::sync::atomic::Ordering::Relaxed);
        for _ in 0..5 {
            pw.key_down_class(KeyClass::Type);
        }
        assert_eq!(hook.0.load(std::sync::atomic::Ordering::Relaxed), before);
        drop(scope);
        pw.key_down_class(KeyClass::Nav);
        assert!(pw.is_empty(), "a closed scope is forgotten");
    }

    #[test]
    fn the_reserve_for_admitting_replies_rises_at_once_and_decays_slowly() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (mut scope, _) = sps_scope(
            vec![(Duration::ZERO, Priority::Interactive, TrustTier::FirstParty)],
            &seen,
        );
        assert_eq!(scope.admit_unit_ns, ADMIT_UNIT_PRIOR_NS);
        // A turn that cost 110 us for ten replies: a unit of 10 us (cost = unit * (n + 1)), at once.
        scope.turn_done(110_000, 10);
        assert_eq!(scope.admit_unit_ns, 10_000);
        // Cheaper turns bring it down by a sixteenth each, not to their own mean.
        scope.turn_done(11_000, 10);
        assert_eq!(scope.admit_unit_ns, 10_000 - 10_000 / 16);
        // One reply that took 12 us is a unit of 6 us: it cannot lower the peak at once.
        scope.turn_done(12_000, 1);
        assert!(scope.admit_unit_ns > 8_000);
        // A turn without replies teaches nothing.
        let before = scope.admit_unit_ns;
        scope.turn_done(500_000, 0);
        assert_eq!(scope.admit_unit_ns, before);
    }

    #[test]
    fn replies_nobody_waited_for_are_admitted_in_a_later_turn() {
        // The refinement plugin answers at once, long before the interactive drain; its reply is
        // still not admitted by the handoff (that would spend the writer's budget on a fact no
        // one waited for), only by the next drain.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (scope, _) = sps_scope(
            vec![
                (
                    Duration::from_micros(30),
                    Priority::Interactive,
                    TrustTier::FirstParty,
                ),
                (Duration::ZERO, Priority::Refinement, TrustTier::FirstParty),
            ],
            &seen,
        );
        let mut b = PluginBridge::new(
            Box::new(scope),
            Arc::new(Governor::default()),
            ScopeSpec::default(),
        );
        b.begin_turn();
        b.upsert(1, w_row(1));
        b.interactive(&[1], &One, gorca_core::plugin_port::now_ns());
        // The interactive plugin may or may not make the (debug build's) window; the refinement
        // one never is admitted by the handoff, however early its reply is in.
        assert!(
            b.live_len() <= 1,
            "only a waited plugin is admitted by the handoff"
        );
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end && b.live_len() < 2 {
            b.drain();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            b.live_len(),
            2,
            "the refinement fact follows on the next drain"
        );
    }

    /// ADR-0031 LG-2 (reviewer probe): a message id is a string the guest chooses; for a third
    /// party it can carry page text or the URL. It must never reach a log.
    #[test]
    fn audit_a_guest_message_id_never_reaches_a_log() {
        let cap = Capture::default();
        let sub = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(cap.clone())
            .finish();
        tracing::subscriber::with_default(sub, || {
            let _ = effects_of(
                vec![Effect::Assert {
                    target: Target::Node(1),
                    group: 1,
                    layer: 0,
                    value: Value::Msg {
                        id: "PAGETEXT-secret-https://intranet.example/x".into(),
                        args: Vec::new(),
                    },
                }],
                "example.audit-msg",
            );
        });
        let log = String::from_utf8(lock(&cap.0).clone()).unwrap();
        assert!(!log.is_empty(), "the capture works");
        assert!(
            !log.contains("PAGETEXT") && !log.contains("intranet.example"),
            "guest text reached a log: {log}"
        );
    }
    /// MF-5 / MF-1: a dropped row never shifts declaration indices, and effective grants
    /// (consent included) decide which manifest actions exist.
    #[test]
    fn vaction_decl_and_match_indices_stay_aligned_after_dropping_rows() {
        let ns = "example.align";
        for lang in [gorca_i18n::Lang::En, gorca_i18n::Lang::Ru] {
            let _ = gorca_i18n::ext::register(ns, lang, "two = Two\nthree = Three\n");
        }
        let text = "manifest-version = 3\n\
            [plugin]\nid = \"example.align\"\nname = \"Align\"\nversion = \"1.0.0\"\n\
            author = \"Jane\"\nworld = \"site\"\nmin-gorca = \"0.12.0\"\n\
            [permissions]\ngrants = [\"offer-actions\", \"navigate\", \"act\"]\n\
            [permissions.offer-actions]\nkinds = [\"open-menu\"]\neffects = [\"cursor\", \"focus\"]\n\
            [match]\nurls = [\"https://hello.example.org/*\"]\n\
            [[watch]]\nid = 1\nclass = \"row\"\n\
            [[vaction]]\non = { watch = 1 }\nid = 1\nlabel = \"missing\"\nkind = \"open-menu\"\n\
            steps = [{ cursor = \"host\" }]\n\
            [[vaction]]\non = { watch = 1 }\nid = 2\nlabel = \"two\"\nkind = \"open-menu\"\n\
            steps = [{ cursor = \"host\" }]\n\
            [[vaction]]\non = { watch = 1 }\nid = 3\nlabel = \"three\"\nkind = \"open-menu\"\n\
            steps = [{ focus = \"host\" }]\n";
        let m = gorca_plugin_host::package::parse_manifest(text).expect("manifest");
        let all = Perms::OFFER_ACTIONS | Perms::NAVIGATE | Perms::ACT;
        let (decls, kept, _) = vaction_decls_with(&m, all, TrustTier::FirstParty);
        assert_eq!(decls.len(), 2);
        assert_eq!(kept, vec![1, 2]);
        assert_eq!(decls[0].action.id, 2);
        assert_eq!(decls[0].action.label.as_ref(), "Two");
        assert_eq!(decls[1].action.id, 3);
        assert_eq!(decls[1].action.label.as_ref(), "Three");
        let row = Row {
            class: Some(Arc::from("row")),
            ..Row::default()
        };
        let hits = vaction_match_rows(&m, &kept, &row);
        assert_eq!(hits, vec![0, 1], "compacted decl indices, not raw rows");
        assert_eq!(decls[hits[0]].action.id, 2);
        assert_eq!(decls[hits[1]].action.id, 3);
        // Without the effective `act` grant (no consent for a third party) row 3 is not offered.
        let no_act = Perms::OFFER_ACTIONS | Perms::NAVIGATE;
        let (decls, kept, _) = vaction_decls_with(&m, no_act, TrustTier::TrustedThirdParty);
        assert_eq!(
            kept,
            vec![1],
            "row 1 by grant-less consent, row 2 kept, row 3 dropped"
        );
        assert_eq!(decls.len(), 1);
        assert_eq!(decls[0].action.id, 2);
        // Without `offer-actions` nothing is offered and no selectors leak.
        let (decls, kept, sels) = vaction_decls_with(&m, Perms::empty(), TrustTier::FirstParty);
        assert!(decls.is_empty() && kept.is_empty() && sels.is_empty());
    }

    /// Manifest v4 rows: checkbox/activate carried for first-party T2; T3 degrades checkbox to
    /// attached; invalid checkbox kinds and third-party activate rows are dropped.
    #[test]
    fn vaction_rows_carry_checkbox_and_activate_with_tier_rules() {
        let ns = "example.vact4";
        for lang in [gorca_i18n::Lang::En, gorca_i18n::Lang::Ru] {
            let _ = gorca_i18n::ext::register(
                ns,
                lang,
                "on = On\noff = Off\nmenu = Menu\nstep = Step\n",
            );
        }
        let text = "manifest-version = 4\n\
            [plugin]\nid = \"example.vact4\"\nname = \"V4\"\nversion = \"1.0.0\"\n\
            author = \"Jane\"\nworld = \"site\"\nmin-gorca = \"0.12.0\"\n\
            [permissions]\ngrants = [\"offer-actions\", \"act\", \"pointer\", \"web-events\"]\n\
            [permissions.offer-actions]\nkinds = [\"toggle\", \"select\", \"open-menu\"]\n\
            effects = [\"activate\", \"focus\", \"pointer\"]\n\
            [match]\nurls = [\"https://hello.example.org/*\"]\n\
            [[watch]]\nid = 1\nclass = \"row\"\n\
            [[vaction]]\non = { watch = 1 }\nid = 1\nlabel = \"on\"\nkind = \"toggle\"\n\
            show = \"checkbox\"\nprimary = true\n\
            steps = [{ activate = { target = \"host\", intent = \"toggle\", verify = { kind = \"state\", within_ms = 300 } } }]\n\
            [[vaction]]\non = { watch = 1 }\nid = 2\nlabel = \"off\"\nkind = \"select\"\n\
            show = \"checkbox\"\nsteps = [{ focus = \"host\" }]\n\
            [[vaction]]\non = { watch = 1 }\nid = 3\nlabel = \"menu\"\nkind = \"open-menu\"\n\
            show = \"checkbox\"\nsteps = [{ focus = \"host\" }]\n";
        let m = gorca_plugin_host::package::parse_manifest(text).expect("manifest");
        let all = Perms::OFFER_ACTIONS | Perms::ACT | Perms::POINTER | Perms::WEB_EVENTS;
        let (decls, kept, _) = vaction_decls_with(&m, all, TrustTier::FirstParty);
        assert_eq!(kept, vec![0, 1], "invalid checkbox kind row dropped");
        assert_eq!(decls.len(), 2);
        assert_eq!(decls[0].action.show, gorca_model::ShowAs::Checkbox);
        assert_eq!(decls[0].action.kind, gorca_model::VActKind::Toggle);
        assert!(matches!(
            &decls[0].action.steps[..],
            [gorca_model::VActStep::Activate(a)]
                if a.target == gorca_model::VActTarget::Host
                    && a.intent == gorca_model::ActivateIntent::Toggle
                    && a.web_events
                    && a.verify.is_some_and(|v| {
                        v.kind == gorca_model::VerifyKind::State && v.within_ms == 300
                    })
        ));
        assert_eq!(decls[1].action.show, gorca_model::ShowAs::Checkbox);
        // T3: checkbox presentation degrades to attached; the activate row is refused.
        let (decls, kept, _) = vaction_decls_with(&m, all, TrustTier::TrustedThirdParty);
        assert_eq!(kept, vec![1, 2], "activate is first-party only in 0.12");
        assert_eq!(decls.len(), 2);
        assert_eq!(decls[0].action.show, gorca_model::ShowAs::Attached);
        assert_eq!(decls[1].action.show, gorca_model::ShowAs::Attached);
    }

    #[test]
    fn plugin_fact_spec_reduces_manifest_and_effective_grants() {
        use gorca_plugin_host::package::ContributeFacts;

        let spec = plugin_fact_spec_for(
            "org.example.notes",
            TrustTier::FirstParty,
            Perms::CONTRIBUTE_FACTS,
            None,
            GrantPolicy::default(),
        )
        .expect("first-party inferred spec");
        assert_eq!(spec.descriptor.name.as_ref(), "org.example.notes");
        assert_eq!(spec.descriptor.class, SourceClass::Inferred);
        assert_eq!(
            spec.identity.tier,
            gorca_model::sem::TrustTier::T2FirstParty
        );
        assert_eq!(spec.grant.class, SourceClass::Inferred);

        // Third-party is T3 and never secondary; missing effective permission or safe mode
        // disables the source.
        let third = plugin_fact_spec_for(
            "org.example.third",
            TrustTier::Untrusted,
            Perms::CONTRIBUTE_FACTS,
            None,
            GrantPolicy::default(),
        )
        .expect("third-party inferred spec");
        assert_eq!(
            third.identity.tier,
            gorca_model::sem::TrustTier::T3Untrusted
        );
        assert!(
            plugin_fact_spec_for(
                "org.example.third",
                TrustTier::Untrusted,
                Perms::empty(),
                None,
                GrantPolicy::default(),
            )
            .is_none()
        );
        assert!(
            plugin_fact_spec_for(
                "org.example.notes",
                TrustTier::FirstParty,
                Perms::CONTRIBUTE_FACTS,
                None,
                GrantPolicy::new(true),
            )
            .is_none()
        );

        let secondary = ContributeFacts {
            groups: Some(vec!["name".to_owned()]),
            class: Some("secondary".to_owned()),
        };
        let fp = plugin_fact_spec_for(
            "org.example.secondary",
            TrustTier::FirstParty,
            Perms::CONTRIBUTE_FACTS,
            Some(&secondary),
            GrantPolicy::default(),
        )
        .expect("first-party secondary spec");
        assert_eq!(fp.descriptor.class, SourceClass::Secondary);
        assert!(
            plugin_fact_spec_for(
                "org.example.secondary",
                TrustTier::TrustedThirdParty,
                Perms::CONTRIBUTE_FACTS,
                Some(&secondary),
                GrantPolicy::default(),
            )
            .is_none()
        );
        let bogus = ContributeFacts {
            groups: None,
            class: Some("primary".to_owned()),
        };
        assert!(
            plugin_fact_spec_for(
                "org.example.notes",
                TrustTier::FirstParty,
                Perms::CONTRIBUTE_FACTS,
                Some(&bogus),
                GrantPolicy::default(),
            )
            .is_none()
        );
    }
}
