// SPDX-License-Identifier: GPL-3.0-or-later
//! The `gorca` daemon: configuration, wiring, signals. The only crate that wires concrete
//! implementations (ADR-0001 section 11, rule 3).
//!
//! Phase 1 (first vertical slice) wires, on one multi-threaded tokio runtime:
//!
//! ```text
//! AT-SPI connector --announce/events/requests--> core (app actors, Reader lane, fetch)
//!                                                   | epoch-tagged utterances
//!                                                   v
//!                       speech lane --> FailoverClient --> voicego (primary) | speech-dispatcher
//! ```
//!
//! - SIGINT and SIGTERM cancel one shared `CancellationToken`; every task ends on it.
//! - SIGUSR1 is caught and ignored. ID-3: `orca --setup` sends SIGUSR1 to a process named
//!   `orca`, whose default action would terminate gorca.
//! - The connector is supervised: if the a11y bus is missing or the connector fails, it is
//!   restarted with backoff while the rest of the daemon (speech, signals) keeps running.
//! - Settings (`gorca.toml`) are loaded, watched (inotify) and published by the config task;
//!   the keymap and lane settings reach the input lane through `ArcSwap` cells.
//! - Keyboard monitoring needs `--impersonate-orca` (the daemon then owns
//!   `org.gnome.Orca.KeyboardMonitor`, never displacing a running Orca). The input lane
//!   classifies keys, runs commands as Reader messages, and applies grab sets through the
//!   Mutter key source. `prctl(comm=orca)` stays off so that a running Orca keeps working next
//!   to this binary.
//!
//! Allowed dependencies: everything in the workspace, since this crate is the wiring point.

mod cli;
mod clipboard;
mod config_task;
mod content;
pub mod content_export;
pub mod control;
mod counters;
mod crash;
mod ctl_cli;
mod diag;
mod dict_cli;
mod dict_files;
mod dict_load;
pub mod field_export;
pub mod graph_export;
mod input;
mod input_file;
mod liveness;
mod notify;
mod onboarding;
mod orca_import;
mod platform;
pub mod plugins;
mod power;
mod probe;
mod rtkit;
mod shell_policy;
mod state;
mod state_launch;
mod takeover;
mod terminal_policy;
mod topology;
mod webbridge_cli;
pub mod weights;
mod wire;
mod wire_sources;

pub use crash::{CrashKind, install_panic_hook, report_main_panic};
pub use diag::{DIAG_USAGE, run_diag_cli};
pub use input_file::run_input_cmd;
pub use liveness::LaneId;
pub use probe::{DaemonProbe, ProbeRead};
pub use shell_policy::ShellPolicy as NativeShellPolicy;
pub use state::{SafeModeCmd, SafeModeOutcome, StateLayout, run_safe_mode_cmd};
pub use terminal_policy::NativeTerminal as NativeTerminalPolicy;
pub use topology::{Arm, LaneRuntimes, build_runtime_for, bulk_pool, finish as finish_topology};

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};
use arc_swap::ArcSwap;
use gorca_connector_accesskit::{AccessKitConnector, AccessKitOptions, AccessKitState};
use gorca_connector_api::{
    AppRegistrar, Connector, ConnectorCtx, SourcePreference as ApiSourcePreference,
};
use gorca_connector_atspi::{AtspiConnector, AtspiOptions, AtspiState};
use gorca_core::{
    ControlMsg, Core, CoreConfig, CoreError, DaemonRequest, DiagNotice, PluginNotice, SpeechCtl,
    SpeechOut, StartupNotice,
};
use gorca_model::{ConnectorId, Prio, Segment, SegmentKind, UttId, Utterance};
use gorca_output_api::SpeechClient;
use gorca_output_api::VoiceParams;
use gorca_rt::{CancellationToken, Clock, EpochCell, TaskExit, TaskSet, mpsc};
use gorca_speech::{
    BackendConnectError, FailoverMode, FailoverNotice, FnBackend, SpeechBackend, SpeechControl,
    SpeechHandle,
};
use gorca_speech_ssip::{SsipClient, SsipOptions};
use gorca_speech_voicego::{VoicegoClient, VoicegoOptions};
use smallvec::smallvec;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tracing_subscriber::EnvFilter;

pub use cli::{
    CliError, ConfigCmd, DictAdd, DictCheck, DictCmd, DictExport, DictFormat, DictImport, DictList,
    DictPreview, DictRemove, FillChoice, InputAction, InputCmd, Options, Parsed, ShellPolicyMode,
    SpeechMode, USAGE, WeightsCmd, cpu_disable_arg, default_ext_dirs, parse, render_doctor_report,
    run_doctor_cmd,
};
pub use config_task::{
    Built, ConfigSource, ConfigTask, ExtStateSource, build as build_settings, run_config_cmd,
};
pub use ctl_cli::CtlCmd;
pub use dict_cli::{DictOutput, run_dict_cmd};
pub use onboarding::{
    OnboardingCliAction, OnboardingHost, OnboardingPaths, run_help_cmd, run_onboarding_cli,
};
pub use orca_import::{ImportOrcaCmd, ImportPaths, run_import_cmd};
pub use platform::{PlatformOverrides, probe as probe_platform};
pub use takeover::{TakeoverCmd, TakeoverEnv, run_takeover_cmd};
pub use webbridge_cli::{WebBridgeAction, WebBridgeCmd, run_webbridge_cmd};
pub use weights::run_weights_cmd;

/// Time given to tasks to finish after shutdown is requested.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const CONNECTOR_BACKOFF_MIN: Duration = Duration::from_millis(500);
const CONNECTOR_BACKOFF_MAX: Duration = Duration::from_secs(5);
/// Utterance ids of daemon announcements start here, clear of the Reader's counter.
const NOTICE_UTT_BASE: u64 = 1 << 62;

/// Install the global `tracing` subscriber (stderr). Call once, before the runtime starts.
pub fn init_tracing() -> Result<()> {
    let filter = EnvFilter::try_from_env("GORCA_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .try_init()
        .map_err(|e| anyhow::anyhow!("installing tracing subscriber: {e}"))
}

/// The multi-threaded runtime for the `workers` lane: one thread per available core (topology
/// arm (a), the default; see [`build_runtime_for`] for the other arms).
pub fn build_runtime() -> Result<tokio::runtime::Runtime> {
    build_runtime_for(Arm::Single, None, None)
}

/// Installed signal streams. Installing is synchronous (it must run inside the runtime), so
/// once [`Signals::install`] returns, the default actions of SIGINT, SIGTERM and SIGUSR1 are
/// already replaced.
#[derive(Debug)]
pub struct Signals {
    int: Signal,
    term: Signal,
    usr1: Signal,
}

impl Signals {
    pub fn install() -> Result<Self> {
        Ok(Self {
            int: signal(SignalKind::interrupt()).context("installing SIGINT handler")?,
            term: signal(SignalKind::terminate()).context("installing SIGTERM handler")?,
            usr1: signal(SignalKind::user_defined1()).context("installing SIGUSR1 handler")?,
        })
    }

    /// Wait for SIGINT or SIGTERM and then cancel `shutdown`. SIGUSR1 is logged and ignored.
    /// `on_signal` runs once before the token is cancelled (writes `session.toml` `stopping`
    /// and sends `STOPPING=1`). Also returns when `shutdown` is cancelled by someone else.
    pub async fn serve(
        mut self,
        shutdown: CancellationToken,
        on_signal: Arc<dyn Fn() + Send + Sync>,
    ) {
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => return,
                _ = self.int.recv() => {
                    tracing::info!("SIGINT received, shutting down");
                    on_signal();
                    shutdown.cancel();
                }
                _ = self.term.recv() => {
                    tracing::info!("SIGTERM received, shutting down");
                    on_signal();
                    shutdown.cancel();
                }
                _ = self.usr1.recv() => {
                    // ID-3: `orca --setup` signals us. TBD: open gorca settings.
                    tracing::info!("SIGUSR1 received, ignored");
                }
            }
        }
    }
}

/// Feeds the core's utterances to the speech lane.
#[derive(Debug, Clone)]
struct LaneOut(SpeechHandle);

impl SpeechOut for LaneOut {
    fn submit(&self, utterance: Utterance) {
        self.0.submit(utterance);
    }

    fn submit_preview(&self, utterance: Utterance, voice: Option<Arc<str>>) {
        self.0.submit_preview(utterance, voice);
    }

    fn submit_say_all(&self, utterance: Utterance, first: bool) {
        self.0.submit_say_all(utterance, first);
    }

    fn notify_epoch(&self) {
        self.0.notify_epoch();
    }

    fn control(&self, ctl: SpeechCtl) {
        self.0.control(match ctl {
            SpeechCtl::SetParams(l) => SpeechControl::SetParams(voice_params(l)),
            SpeechCtl::SetCapitals(c) => SpeechControl::SetCapitals(gorca_speech::CapitalFx {
                pitch_delta: capital_pitch_delta(c.pitch_percent),
                cue: c.cue,
            }),
            SpeechCtl::Pause => SpeechControl::Pause,
            SpeechCtl::Resume => SpeechControl::Resume,
            SpeechCtl::Mute(m) => SpeechControl::Mute(m),
        });
    }
}

/// Core levels are 0 to 100 with 50 (rate, pitch) and 100 (volume) as the service's default;
/// the speech clients take -100 to 100 around their own default. Volume only attenuates, so a
/// default configuration never makes the voice louder than the service's setting.
fn voice_params(l: gorca_core::VoiceLevels) -> VoiceParams {
    let centred = |v: u8| i8::try_from((i16::from(v) - 50) * 2).unwrap_or(0);
    VoiceParams {
        rate: centred(l.rate),
        pitch: centred(l.pitch),
        volume: i8::try_from(i16::from(l.volume) - 100).unwrap_or(0),
    }
}

/// `speech.caps_pitch_change` is in steps of the 0 to 100 pitch setting (NVDA's
/// `capPitchChange`); the wire scale has two units per step.
fn capital_pitch_delta(percent: u8) -> i8 {
    i8::try_from((u16::from(percent.min(50)) * 2).min(100)).unwrap_or(100)
}

fn unavailable(name: &'static str) -> Arc<dyn SpeechBackend> {
    Arc::new(FnBackend::new(name, move |_deadline| async move {
        Err(BackendConnectError::new(name, "no socket path is known"))
    }))
}

fn voicego_backend(opts: &Options) -> Arc<dyn SpeechBackend> {
    let Some(path) = opts.voicego_socket.clone() else {
        return unavailable("voicego");
    };
    let mut vopts = VoicegoOptions::with_path(path);
    vopts.allowed_peer_uids.clone_from(&opts.speech_peer_uids);
    if !opts.no_cues {
        if let Some((dir, cues)) = resolve_sound_theme(&opts.sound_theme_dirs) {
            tracing::info!(dir = %dir.display(), cues = cues.len(), "cue sound theme offered to voicego");
            vopts.sound_theme = Some(dir);
            vopts.theme_cues = cues;
        } else {
            tracing::info!("no complete cue sound theme found: no cues through voicego");
        }
    }
    // The first connection is the normal startup path and stays probe-free. Every later
    // connection is a reconnect after a failure or a background probe while speech-dispatcher
    // is active: check the engine with voicego's silent health probe, because a server whose
    // engine is dead accepts the handshake and then refuses speech with 503. Without this a
    // probe would immediately "restore" a still-dead voicego and lose the next utterance.
    let first = Arc::new(AtomicBool::new(true));
    Arc::new(FnBackend::new("voicego", move |deadline| {
        let vopts = vopts.clone();
        let checked = !first.swap(false, Ordering::AcqRel);
        async move {
            let res = if checked {
                VoicegoClient::connect_checked(&vopts, deadline).await
            } else {
                VoicegoClient::connect(&vopts, deadline).await
            };
            res.map(|c| Box::new(c) as Box<dyn SpeechClient>)
                .map_err(|e| BackendConnectError::new("voicego", e.to_string()))
        }
    }))
}

/// The first candidate directory that is absolute and holds a WAV file for at least one cue,
/// with the cues it has. A theme that lacks a newer cue plays the cues it has; only the missing
/// ones are silent.
fn resolve_sound_theme(
    dirs: &[std::path::PathBuf],
) -> Option<(std::path::PathBuf, Vec<gorca_output_api::CueId>)> {
    dirs.iter().filter(|d| d.is_absolute()).find_map(|d| {
        let cues: Vec<_> = gorca_output_api::CueId::kinds()
            .filter(|c| d.join(format!("{}.wav", c.name())).is_file())
            .collect();
        (!cues.is_empty()).then(|| (d.clone(), cues))
    })
}

fn ssip_backend(opts: &Options) -> Arc<dyn SpeechBackend> {
    let Some(path) = opts.ssip_socket.clone() else {
        return unavailable("speech-dispatcher");
    };
    let mut sopts = SsipOptions::with_path(path);
    sopts.allowed_peer_uids.clone_from(&opts.speech_peer_uids);
    // Cues are the stock `sound-icons` of speech-dispatcher, and only when they are installed:
    // a module that cannot load the file would speak the icon's name.
    sopts.cue_icons = !opts.no_cues
        && gorca_speech_ssip::icons_installed(std::path::Path::new(
            gorca_speech_ssip::SSIP_ICON_DIR,
        ));
    Arc::new(FnBackend::new("speech-dispatcher", move |deadline| {
        let sopts = sopts.clone();
        async move {
            SsipClient::connect(&sopts, deadline)
                .await
                .map(|c| Box::new(c) as Box<dyn SpeechClient>)
                .map_err(|e| BackendConnectError::new("speech-dispatcher", e.to_string()))
        }
    }))
}

/// The speech backends in order and the failover mode for `--speech`.
fn speech_plan(opts: &Options) -> (Vec<Arc<dyn SpeechBackend>>, FailoverMode) {
    match opts.speech {
        SpeechMode::Auto => (
            vec![voicego_backend(opts), ssip_backend(opts)],
            FailoverMode::Auto,
        ),
        SpeechMode::Voicego => (vec![voicego_backend(opts)], FailoverMode::Only(0)),
        SpeechMode::Ssip => (vec![ssip_backend(opts)], FailoverMode::Only(0)),
    }
}

fn notice_text(n: FailoverNotice) -> String {
    match n {
        FailoverNotice::Fallback { from, to } => {
            gorca_i18n::msg!(SpeechFallback, from = from, to = to)
        }
        FailoverNotice::Restored { backend } => gorca_i18n::msg!(SpeechRestored, backend = backend),
        FailoverNotice::Unavailable => {
            gorca_i18n::t(gorca_i18n::MsgId::SpeechUnavailable).to_owned()
        }
    }
}

/// Speaks failover notices ("voicego unavailable, using speech-dispatcher"). They are
/// announcements, not answers to a key press, so they never cancel and survive focus changes.
async fn announce_notices(
    mut notices: mpsc::Receiver<FailoverNotice>,
    speech: SpeechHandle,
    epoch: Arc<EpochCell>,
) {
    let mut next = NOTICE_UTT_BASE;
    while let Some(n) = notices.recv().await {
        tracing::warn!(notice = ?n, "speech backend changed");
        next += 1;
        let u = Utterance {
            id: UttId(next),
            segments: smallvec![Segment::new(Arc::from(notice_text(n)), SegmentKind::Text)],
            lang: None,
            epoch: epoch.current(),
            prio: Prio::Message,
            may_refine: false,
            survives_focus_change: true,
            ttl_secs: 0,
            refines: None,
        };
        speech.submit(u);
    }
}

/// Keep the AT-SPI connector running: restart it with backoff when it fails (bus missing,
/// connection lost). Returns when `shutdown` is cancelled.
async fn supervise_connector(
    opts: AtspiOptions,
    state: AtspiState,
    registry: AppRegistrar,
    shutdown: CancellationToken,
) {
    let mut backoff = CONNECTOR_BACKOFF_MIN;
    loop {
        let started = tokio::time::Instant::now();
        let ctx = ConnectorCtx {
            id: registry.connector(),
            registry: registry.clone(),
            shutdown: shutdown.child_token(),
            clock: Clock::System,
        };
        let connector = Box::new(AtspiConnector::with_state(opts.clone(), state.clone()));
        match connector.run(ctx).await {
            Ok(()) => return,
            Err(e) => tracing::warn!(error = %e, ?backoff, "AT-SPI connector failed; retrying"),
        }
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(backoff) => {}
        }
        // A connector that ran for a while was healthy: start the backoff over.
        backoff = if started.elapsed() > Duration::from_secs(30) {
            CONNECTOR_BACKOFF_MIN
        } else {
            (backoff * 2).min(CONNECTOR_BACKOFF_MAX)
        };
    }
}

/// Keep the AccessKit connector running: restart it with backoff on failure (bad socket,
/// listener error) while the rest keeps running. Returns when `shutdown` is cancelled.
async fn supervise_accesskit(
    socket: PathBuf,
    state: AccessKitState,
    registry: AppRegistrar,
    shutdown: CancellationToken,
) {
    let mut backoff = CONNECTOR_BACKOFF_MIN;
    loop {
        let started = tokio::time::Instant::now();
        let ctx = ConnectorCtx {
            id: registry.connector(),
            registry: registry.clone(),
            shutdown: shutdown.child_token(),
            clock: Clock::System,
        };
        let connector = Box::new(AccessKitConnector::with_state(
            AccessKitOptions::unix(socket.clone()),
            state.clone(),
        ));
        match connector.run(ctx).await {
            Ok(()) => return,
            Err(e) => tracing::warn!(
                error = %e,
                ?backoff,
                "AccessKit connector failed; retrying"
            ),
        }
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(backoff) => {}
        }
        backoff = if started.elapsed() > Duration::from_secs(30) {
            CONNECTOR_BACKOFF_MIN
        } else {
            (backoff * 2).min(CONNECTOR_BACKOFF_MAX)
        };
    }
}

/// Resolve the effective AccessKit socket: the configured absolute path, or
/// `$XDG_RUNTIME_DIR/gorca/accesskit.sock` from the daemon's already-resolved runtime dir.
fn resolve_accesskit_socket(
    configured: &str,
    runtime_dir: Option<&std::path::Path>,
) -> Option<PathBuf> {
    if !configured.is_empty() {
        return Some(PathBuf::from(configured));
    }
    runtime_dir.map(|d| d.join("gorca").join("accesskit.sock"))
}

/// What the daemon returns for `main` to map to an exit code (ADR-0013 section 2.1).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RunExit {
    /// Clean stop after SIGTERM/SIGINT: exit 0.
    Clean,
    /// Intentional clean restart (leaving safe mode): exit 75.
    Restart,
    /// Internal crash: exit 70.
    Crash,
}

/// Extension host health for counters and crash stats. Test-only fault injection is still
/// reported through the real slot counters; `degraded` is sticky once any fault or disable occurs.
fn ext_counters_extra(stats: Option<&Arc<gorca_ext_host::ExtStats>>) -> String {
    let Some(stats) = stats else {
        return String::new();
    };
    let s = stats.snapshot();
    format!(
        "extension_attached = {}\nextension_hook_calls = {}\nextension_faults = {}\nextension_resets = {}\nextension_disabled = {}\nextension_rebuilds = {}\nextension_busy_skips = {}\nextension_degraded = {}\n",
        s.attached,
        s.hook_calls,
        s.faults,
        s.resets,
        s.disabled,
        s.rebuilds,
        s.busy_skips,
        s.faults > 0 || s.disabled > 0 || s.busy_skips > 0,
    )
}

/// Redacted AccessKit counters for `gorca ctl status`, counters.toml and the diagnostics bundle.
fn accesskit_counters_extra(state: Option<&AccessKitState>) -> String {
    let Some(state) = state else {
        return String::new();
    };
    let c = state.counters();
    format!(
        "accesskit_connections = {}\naccesskit_active_sessions = {}\naccesskit_updates_applied = {}\naccesskit_updates_invalid = {}\naccesskit_updates_dropped_stale = {}\naccesskit_nodes_live = {}\naccesskit_actions_sent = {}\naccesskit_stale_reads = {}\naccesskit_session_panics = {}\naccesskit_protocol_errors = {}\naccesskit_bytes_in = {}\naccesskit_snapshot_retries = {}\naccesskit_announce_retries = {}\n",
        c.connections,
        c.active_sessions,
        c.updates_applied,
        c.updates_invalid,
        c.updates_dropped_stale,
        c.nodes_live,
        c.actions_sent,
        c.stale_reads,
        c.session_panics,
        c.protocol_errors,
        c.bytes_in,
        c.snapshot_retries,
        c.announce_retries,
    )
}

/// The daemon-side configuration a diagnostics bundle needs.
#[derive(Clone, Debug)]
pub(crate) struct DiagWiring {
    pub(crate) state_dir: PathBuf,
    pub(crate) config_dir: PathBuf,
    pub(crate) home: Option<PathBuf>,
    pub(crate) version_env: BTreeMap<String, String>,
}

/// The state record shared by the signal handler, the run loop and `session.safe_mode_off`.
type SessionCell = Arc<Mutex<state::Session>>;
type SignalSession = Arc<Mutex<Option<SessionCell>>>;

fn session_phase(cell: &SessionCell, phase: state::Phase) {
    let mut s = cell.lock().unwrap_or_else(PoisonError::into_inner);
    s.set_phase(phase);
}

fn session_finish_clean(cell: &SessionCell) {
    let mut s = cell.lock().unwrap_or_else(PoisonError::into_inner);
    s.finish_clean();
}

/// Safe-mode CLI using the live boot id and clock. Leaving safe mode requests a unit restart
/// only when the persisted flag was actually set; `gorca safe-mode off` in normal mode clears
/// nothing and does not restart a healthy gorca.
pub fn safe_mode_cmd(cmd: SafeModeCmd, layout: &StateLayout) -> SafeModeOutcome {
    let was_safe = matches!(cmd, SafeModeCmd::Off)
        && layout.state_dir.as_ref().is_some_and(|dir| {
            state::SessionRecord::load(&dir.join("session.toml"))
                .is_some_and(|record| record.safe_mode)
        });
    let mut out = state::safe_mode_cmd(cmd, layout);
    if matches!(cmd, SafeModeCmd::Off) && out.restart && !was_safe {
        out.restart = false;
    }
    out
}

/// Clear the user unit's start-limit counter before an intentional exit 75. The counter counts
/// exit-75 forced restarts too (ADR-0013 section 3), so leaving safe mode on the third start
/// without this ends in `start-limit-hit` and starts `gorca-fallback.service`. A private-session
/// run has no unit; the failure is logged and bounded to 2 s so it cannot block the leave path.
pub(crate) async fn reset_start_limit() {
    let mut cmd = tokio::process::Command::new("systemctl");
    cmd.args(["--user", "reset-failed", "gorca.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(2), cmd.status()).await {
        Ok(Ok(status)) if status.success() => {
            tracing::info!("start limit cleared for gorca.service");
        }
        Ok(Ok(status)) => {
            tracing::warn!(
                ?status,
                "systemctl --user reset-failed gorca.service failed"
            );
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "cannot run systemctl --user reset-failed gorca.service");
        }
        Err(_) => {
            tracing::warn!("systemctl --user reset-failed gorca.service timed out");
        }
    }
}

async fn send_control(control: &mpsc::Sender<ControlMsg>, msg: ControlMsg) {
    let send = control.send(msg);
    if tokio::time::timeout(Duration::from_millis(250), send)
        .await
        .is_err()
    {
        tracing::warn!("the reader did not take a control message in time");
    }
}

#[allow(clippy::too_many_arguments)] // one owner task for the two daemon requests
async fn serve_daemon_requests(
    mut rx: mpsc::Receiver<DaemonRequest>,
    control: mpsc::Sender<ControlMsg>,
    counters: counters::SnapshotFn,
    diag: Option<DiagWiring>,
    session: Option<SessionCell>,
    session_address: Option<String>,
    settings_bin: Option<std::path::PathBuf>,
    safe_mode: bool,
    onboarding_host: Option<OnboardingHost>,
    shutdown: CancellationToken,
    restart: Arc<AtomicBool>,
    notifier: notify::Notifier,
) {
    while let Some(req) = rx.recv().await {
        match req {
            DaemonRequest::SaveDiagnostics => {
                let side = tokio::spawn({
                    let counters = Arc::clone(&counters);
                    let diag = diag.clone();
                    async move {
                        let Some(diag) = diag else {
                            return Err("no state or configuration directory is known".to_owned());
                        };
                        let counters_toml = counters();
                        diag::save_bundle(
                            diag.state_dir,
                            diag.config_dir,
                            diag.home,
                            diag.version_env,
                            counters_toml,
                            true,
                        )
                        .await
                    }
                });
                let notice = match side.await {
                    Ok(Ok(path)) => {
                        tracing::info!(path = %path.display(), "diagnostics bundle written");
                        DiagNotice::Saved(Arc::from(path.to_string_lossy().into_owned()))
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, "diagnostics bundle failed");
                        DiagNotice::Failed
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "diagnostics task failed");
                        DiagNotice::Failed
                    }
                };
                send_control(&control, ControlMsg::Diagnostics(notice)).await;
            }
            DaemonRequest::OpenSettings => {
                let address = session_address.clone();
                let settings_bin = settings_bin.clone();
                tokio::spawn(async move {
                    let deadline = state_launch::launch_deadline();
                    match state_launch::launch_settings(
                        address.as_deref(),
                        None,
                        settings_bin.as_deref(),
                        deadline,
                    )
                    .await
                    {
                        Ok(outcome) => tracing::info!(?outcome, "settings window opened"),
                        Err(e) => tracing::warn!(error = %e, "settings window could not be opened"),
                    }
                });
            }
            DaemonRequest::Onboarding(req) => {
                let is_import =
                    matches!(req, gorca_core::onboarding::OnboardingRequest::ImportOrca);
                let notice = if let Some(host) = onboarding_host.clone() {
                    let job = tokio::task::spawn_blocking(move || {
                        onboarding::handle_request(&host.paths, &host.lang, &req)
                    });
                    match tokio::time::timeout(Duration::from_secs(10), job).await {
                        Ok(Ok(n)) => n,
                        Ok(Err(e)) => {
                            tracing::warn!(error = %e, "onboarding task failed");
                            Some(if is_import {
                                gorca_core::onboarding::OnboardingNotice::ImportDone {
                                    summary: None,
                                    error: None,
                                }
                            } else {
                                gorca_core::onboarding::OnboardingNotice::SaveFailed
                            })
                        }
                        Err(_) => {
                            tracing::warn!("onboarding request timed out");
                            Some(if is_import {
                                gorca_core::onboarding::OnboardingNotice::ImportDone {
                                    summary: None,
                                    error: None,
                                }
                            } else {
                                gorca_core::onboarding::OnboardingNotice::SaveFailed
                            })
                        }
                    }
                } else {
                    Some(if is_import {
                        gorca_core::onboarding::OnboardingNotice::ImportDone {
                            summary: None,
                            error: None,
                        }
                    } else {
                        gorca_core::onboarding::OnboardingNotice::SaveFailed
                    })
                };
                if let Some(notice) = notice {
                    send_control(&control, ControlMsg::Onboarding(notice)).await;
                }
            }
            DaemonRequest::Quit => {
                tracing::info!("gorca.quit requested: stopping cleanly");
                if let Some(cell) = &session {
                    let mut s = cell.lock().unwrap_or_else(PoisonError::into_inner);
                    s.set_phase(state::Phase::Stopping);
                }
                notifier.stopping();
                // Let the "quitting" announcement reach the speech server before exit.
                tokio::select! {
                    () = shutdown.cancelled() => {}
                    () = tokio::time::sleep(Duration::from_millis(500)) => {}
                }
                shutdown.cancel();
                return;
            }
            DaemonRequest::LeaveSafeMode => {
                if !safe_mode {
                    tracing::info!("session.safe_mode_off ignored: not running in safe mode");
                    continue;
                }
                if let Some(cell) = &session {
                    let mut s = cell.lock().unwrap_or_else(PoisonError::into_inner);
                    s.clear_safe_mode();
                    s.set_phase(state::Phase::Stopping);
                }
                restart.store(true, Ordering::Release);
                notifier.stopping();
                // Clear the start limit before exiting 75: the counter counts forced restarts
                // too, and a leave on the third start must not hit `start-limit-hit`.
                reset_start_limit().await;
                // Let the "leaving safe mode, restarting" announcement reach the speech server.
                tokio::select! {
                    () = shutdown.cancelled() => {}
                    () = tokio::time::sleep(Duration::from_millis(500)) => {}
                }
                shutdown.cancel();
                return;
            }
        }
    }
}

/// Names whose normal completion while running is unexpected (the daemon's core lanes).
fn is_core_task(name: &str) -> bool {
    matches!(
        name,
        "signals"
            | "liveness"
            | "counters"
            | "daemon-requests"
            | "config"
            | "speech-lane"
            | "speech-failover"
            | "atspi-connector"
            | "accesskit-connector"
            | "keyboard-source"
            | "key-pump"
            | "key-notices"
            | "speech-notices"
    )
}

/// Run the daemon with signal handling until a signal or `shutdown`.
pub async fn run(opts: Options, shutdown: CancellationToken) -> Result<RunExit> {
    // Handlers are installed before the "started" line, so a supervisor (or a test) that
    // signals right after seeing it cannot hit the default action.
    let signals = Signals::install()?;
    let notifier = opts.notify.notifier();
    let slot: SignalSession = Arc::new(Mutex::new(None));
    let mut tasks = TaskSet::new(shutdown.clone());
    let on_signal: Arc<dyn Fn() + Send + Sync> = {
        let slot = Arc::clone(&slot);
        let notifier = notifier.clone();
        Arc::new(move || {
            if let Some(cell) = slot.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                // `stopping` before cancellation: a later SIGKILL during shutdown is clean.
                session_phase(cell, state::Phase::Stopping);
            }
            notifier.stopping();
        })
    };
    tasks.spawn("signals", signals.serve(shutdown.clone(), on_signal));
    let result = run_inner(opts, shutdown.clone(), None, None, Some(slot)).await;
    shutdown.cancel();
    tasks.shutdown(SHUTDOWN_GRACE).await;
    result
}

/// The daemon without signal handlers (tests run several in one process).
pub async fn run_with(opts: Options, shutdown: CancellationToken) -> Result<()> {
    match run_inner(opts, shutdown, None, None, None).await? {
        RunExit::Clean | RunExit::Restart => Ok(()),
        RunExit::Crash => Err(anyhow::anyhow!("the daemon crashed")),
    }
}

/// How a test chooses the fill policy of every application (the product always runs R0).
pub type PolicyFactory = Arc<dyn Fn() -> Box<dyn gorca_mirror::fill::FillPolicy> + Send + Sync>;

/// [`run_with`] that hands a [`DaemonProbe`] to `on_ready` once the daemon is wired (the
/// test-only debug accessor of the B-1 conformance suite).
pub async fn run_with_probe(
    opts: Options,
    shutdown: CancellationToken,
    on_ready: impl FnOnce(DaemonProbe) + Send + 'static,
) -> Result<()> {
    match run_inner(opts, shutdown, None, Some(Box::new(on_ready)), None).await? {
        RunExit::Clean | RunExit::Restart => Ok(()),
        RunExit::Crash => Err(anyhow::anyhow!("the daemon crashed")),
    }
}

/// [`run_with_probe`] with the fill policy of the apps chosen by the caller. Only tests of the
/// shared fill code need it (the null policy never requests anything).
pub async fn run_with_policy(
    opts: Options,
    shutdown: CancellationToken,
    policy: PolicyFactory,
    on_ready: impl FnOnce(DaemonProbe) + Send + 'static,
) -> Result<()> {
    match run_inner(opts, shutdown, Some(policy), Some(Box::new(on_ready)), None).await? {
        RunExit::Clean | RunExit::Restart => Ok(()),
        RunExit::Crash => Err(anyhow::anyhow!("the daemon crashed")),
    }
}

/// The plugin runtime (ADR-0026, M18a): only when `[plugins] enabled` is set in the settings
/// file. Packages load on a blocking thread; a failure leaves the daemon running without
/// plugins.
async fn wire_plugins(core: Core, opts: &Options, prewake: Arc<plugins::Prewake>) -> Core {
    let (settings, synthetic_structure) = match &opts.config_path {
        Some(p) => config_task::startup_plugins(p).await,
        None => (
            gorca_config::PluginsSettings::default(),
            gorca_config::ReportSettings::default().synthetic_structure,
        ),
    };
    if !settings.enabled {
        return core;
    }
    if gorca_connector_atspi::identity_uses_helper() {
        // A hardened user unit (PrivateTmp=, ProtectSystem=, ...) runs in a private user
        // namespace and the kernel refuses /proc/<pid>/exe of other processes there: identities
        // come from the identity helper (gorca-identity.service), outside the sandbox.
        let socket = gorca_connector_atspi::identity_socket();
        if socket.as_ref().is_some_and(|p| p.exists()) {
            tracing::info!("application identities come from the identity helper");
        } else {
            tracing::warn!(
                unit = gorca_connector_atspi::IDENTITY_HELPER_UNIT,
                "gorca runs in a private user namespace and the identity helper socket is \
                 missing: application identities stay unverified and URL-scoped plugins will \
                 not open until the helper unit is started"
            );
        }
    }
    let mut popts = opts.plugins.clone();
    popts.scheduler = match settings.scheduler {
        gorca_config::PluginScheduler::Labels => plugins::SchedulerPolicy::Labels,
        gorca_config::PluginScheduler::Sps => plugins::SchedulerPolicy::Sps,
    };
    popts.idle_lease = match settings.idle_lease {
        gorca_config::PluginIdleLease::Auto => plugins::IdleLeasePolicy::Auto,
        gorca_config::PluginIdleLease::Off => plugins::IdleLeasePolicy::Off,
    };
    popts.placement = match settings.placement {
        gorca_config::PluginPlacement::Auto => plugins::PlacementPolicy::Auto,
        gorca_config::PluginPlacement::Off => plugins::PlacementPolicy::Off,
    };
    match tokio::task::spawn_blocking(move || plugins::PluginRuntime::load_prewake(&popts, prewake))
        .await
    {
        Ok(rt) => {
            tracing::info!(plugins = ?rt.ids(), "plugin runtime ready");
            // ADR-0029 section 2.7: containers need both `[plugins] synthetic` (the build
            // opt-in) and `report.synthetic_structure` (the user's view). Both default on;
            // the report switch is live (`report.synthetic_structure_toggle`, SF-8).
            rt.set_structure_optin(settings.synthetic);
            rt.set_synthetic(synthetic_structure);
            rt.start_watch();
            // Add-on notices (ADR-0031 §2.3.2) travel to the Reader over the control channel;
            // the Reader gates each `report.addon_*` field and speaks the trust-file notice
            // always.
            let control = core.reader_senders().control.clone();
            let (ntx, mut nrx) = tokio::sync::mpsc::unbounded_channel::<plugins::Notice>();
            rt.set_notice_sink(move |n| {
                let _ = ntx.send(n);
            });
            tokio::spawn(async move {
                while let Some(n) = nrx.recv().await {
                    match &n {
                        plugins::Notice::TrustFileUnusable(code) => {
                            tracing::warn!(code = %code, "trust file unusable: third-party plugins are off");
                        }
                        plugins::Notice::AddonFound { id, .. } => {
                            tracing::info!(id = %id, "add-on found, not trusted");
                        }
                        plugins::Notice::AddonChanged { id, .. } => {
                            tracing::info!(id = %id, "add-on changed since it was trusted");
                        }
                        plugins::Notice::AddonIncompatible { id, .. } => {
                            tracing::info!(id = %id, "add-on does not link against this gorca");
                        }
                    }
                    let msg = match n {
                        plugins::Notice::TrustFileUnusable(_) => PluginNotice::TrustFileUnusable,
                        plugins::Notice::AddonFound { name, .. } => {
                            PluginNotice::AddonFound { name: name.into() }
                        }
                        plugins::Notice::AddonChanged { name, .. } => {
                            PluginNotice::AddonChanged { name: name.into() }
                        }
                        plugins::Notice::AddonIncompatible { name, .. } => {
                            PluginNotice::AddonIncompatible { name: name.into() }
                        }
                    };
                    send_control(&control, ControlMsg::Plugin(msg)).await;
                }
            });
            core.with_plugins(rt)
        }
        Err(e) => {
            tracing::error!(error = %e, "plugin loading failed: running without plugins");
            core
        }
    }
}

#[allow(clippy::too_many_lines)] // one linear wiring sequence (CF-2)
async fn run_inner(
    mut opts: Options,
    shutdown: CancellationToken,
    policy: Option<PolicyFactory>,
    on_ready: Option<Box<dyn FnOnce(DaemonProbe) + Send>>,
    signal_slot: Option<SignalSession>,
) -> Result<RunExit> {
    // Supervisor state first: the safe-mode decision and the unclean-exit record gate the rest.
    let boot = state::boot_id();
    let (session, startup) =
        state::Session::start(&opts.layout, opts.safe_mode, state::now_unix_ms(), &boot);
    let session_cell: SessionCell = Arc::new(Mutex::new(session));
    if let Some(slot) = &signal_slot {
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&session_cell));
    }
    let safe_mode = startup.safe_mode;
    let state_dir = opts.layout.state_dir.clone();
    if let Some(dir) = &state_dir
        && let Err(e) = graph_export::install_keys(dir)
    {
        tracing::warn!(error = %e, "graph resolution key unavailable; using a per-run key");
    }
    let notifier = opts.notify.notifier();
    let mut startup_notices = vec![StartupNotice::Restart {
        unclean: startup.unclean,
        report_written: startup.report_written,
    }];
    if safe_mode {
        tracing::warn!(
            reason = startup
                .reason
                .map_or("unknown", state::SafeModeReason::name),
            "safe mode: extensions, add-ons, plugins and user settings are off"
        );
        startup_notices.push(StartupNotice::SafeMode);
        // ADR-0011 section 2.9: the global file stays readable and editable in safe mode so a
        // bad setting can be repaired; the profiles, dictionaries, symbols, extensions and
        // plugins stay off (ConfigSource.safe_mode).
        opts.safe_mode = true;
        notifier.status("safe mode");
    }
    // First-run onboarding and one-time "what's new" (ADR-0012 §2.9). Safe mode, shadow mode
    // and GORCA_ONBOARDING=0 never start it and write nothing.
    let onboarding_paths = onboarding::OnboardingPaths::from_options(&opts);
    let onboarding_lang = opts.env_language.clone();
    let onboarding_host = onboarding_paths.as_ref().map(|paths| OnboardingHost {
        paths: paths.clone(),
        lang: onboarding_lang,
    });
    let onboarding_boot = onboarding_paths.as_ref().map_or_else(
        || gorca_core::onboarding::OnboardingBoot::None,
        |paths| {
            onboarding::resolve_boot(
                paths,
                opts.onboarding_disabled || opts.shadow,
                safe_mode,
                gorca_core::onboarding::CURRENT_VERSION,
            )
        },
    );
    // `[speech] backend` applies when neither `--speech` nor the environment chose one.
    if opts.speech == SpeechMode::Auto
        && let Some(path) = opts.config_path.clone()
        && let Some(b) = config_task::startup_backend(&path).await
    {
        opts.speech = match b {
            gorca_config::Backend::Auto => SpeechMode::Auto,
            gorca_config::Backend::Voicego => SpeechMode::Voicego,
            gorca_config::Backend::Ssip => SpeechMode::Ssip,
        };
    }
    // `[webbridge]` is read once at startup (ADR-0040 §2.9, schema 14): off by default, restart
    // scoped and forced off in safe mode/shadow mode. With it off no socket or actor exists and
    // every activation degrades identically to the no-bridge path.
    let webbridge_enabled = if safe_mode || opts.shadow {
        false
    } else {
        match opts.config_path.clone() {
            Some(path) => config_task::startup_webbridge(&path).await.enabled,
            None => gorca_config::WebBridgeSettings::default().enabled,
        }
    };
    // `[sources]` is read once at startup (ADR-0014 section 10): connector lifecycle and
    // ownership preference are fixed for the process lifetime, and hot reload never starts or
    // stops the connector.
    let source_settings = match opts.config_path.clone() {
        Some(path) => config_task::startup_sources(&path).await,
        None => gorca_config::SourcesSettings::default(),
    };
    let mut accesskit_socket = if source_settings.accesskit {
        resolve_accesskit_socket(
            &source_settings.accesskit_socket,
            opts.runtime_dir.as_deref(),
        )
    } else {
        None
    };
    if source_settings.accesskit && safe_mode {
        tracing::info!("safe mode: AccessKit connector is off");
        accesskit_socket = None;
    } else if source_settings.accesskit && accesskit_socket.is_none() {
        tracing::warn!(
            "sources.accesskit is on but there is no runtime directory or socket path; connector is off"
        );
    }
    // `[experimental]` is read once at startup (ADR-0036 §4.3, ADR-0037 §4.1): every key is Base
    // and Apply::Restart. Safe mode forces every effective value off while the global file stays
    // readable/editable.
    let experimental = match opts.config_path.clone() {
        Some(path) => config_task::startup_experimental(&path).await,
        None => gorca_config::ExperimentalSettings::default(),
    };
    let content_wanted = experimental.representation && experimental.semantic_graph;
    let experimental = if safe_mode {
        if experimental.representation
            || experimental.related
            || experimental.summaries
            || experimental.map_surface
            || experimental.semantic_graph
            || experimental.semantic_alternative
        {
            tracing::info!("safe mode: experimental representation preview is off");
        }
        if experimental.experience
            || experimental.experience_heuristics
            || experimental.experience_model
            || experimental.experience_map
            || experimental.learned_weights
        {
            tracing::info!("safe mode: experimental experience preview is off");
        }
        experimental.safe_off()
    } else {
        experimental
    };
    let (representation, repr_rx) =
        gorca_core::representation::RepresentationRuntime::from_experimental(
            &experimental,
            gorca_graph::GraphKeys::process_keys(),
        );
    if safe_mode {
        representation.note_safe_off();
        if content_wanted {
            representation.note_content_safe_off();
        }
    }
    if representation.learned_requested() {
        if let Some(path) = opts.weights_pack.as_deref() {
            match weights::read_pack_file(path) {
                Ok(bytes) => match representation.install_learned_pack(&bytes) {
                    Ok(summary) => tracing::info!(
                        pack_id = %summary.header.pack_id,
                        pack_version = %summary.header.pack_version,
                        kind = summary.header.kind.name(),
                        sha256 = %summary.sha256,
                        bytes = summary.bytes,
                        "learned weights pack loaded"
                    ),
                    Err(err) => tracing::warn!(
                        error = %err,
                        path = %path.display(),
                        "learned weights pack rejected; using closed-form baseline"
                    ),
                },
                Err(err) => {
                    representation.note_learned_pack_failure();
                    tracing::warn!(
                        error = %err,
                        path = %path.display(),
                        "learned weights pack unavailable; using closed-form baseline"
                    );
                }
            }
        } else {
            representation.note_learned_pack_failure();
            tracing::warn!(
                "experimental.learned_weights is on but no weights pack path is configured; using closed-form baseline"
            );
        }
    }
    let repr_counters = representation.clone();
    let experience_state = if safe_mode {
        None
    } else {
        state_dir.as_ref().map(|d| d.join("experience"))
    };
    let (experience, experience_rx) = gorca_core::experience::ExperienceRuntime::from_experimental(
        &experimental,
        experience_state,
    );
    let exp_counters = experience.clone();
    let (map_runtime, map_rx) =
        gorca_core::map::MapRuntime::from_experimental(&experimental, experience.clone());
    let accesskit_enabled = accesskit_socket.is_some();
    let source_preference = if accesskit_enabled {
        match source_settings.prefer {
            gorca_config::SourcePreference::Atspi => ApiSourcePreference::Atspi,
            gorca_config::SourcePreference::AccessKit => ApiSourcePreference::AccessKit,
        }
    } else {
        // With AccessKit off, AT-SPI is the only source and must also own unverified apps.
        ApiSourcePreference::Atspi
    };
    // `info.battery`: UPower over the system bus, read-only, under a 250 ms deadline.
    gorca_core::install_power_source(std::sync::Arc::new(power::UPower));
    let mut tasks = TaskSet::new(shutdown.child_token());
    let mut liveness = liveness::Liveness::new(state_dir.clone(), notifier.clone());
    let reader_probe = liveness.lane(liveness::LaneId::Reader);
    let core = Core::new(CoreConfig {
        shutdown_grace: SHUTDOWN_GRACE,
        lazy_attrs: opts.lazy_attrs,
        source_preference,
        ..CoreConfig::default()
    })
    .with_startup_notices(startup_notices)
    .with_onboarding_boot(onboarding_boot)
    .with_reader_probe(reader_probe)
    .with_fact_safe_mode(safe_mode)
    .with_representation(representation, repr_rx)
    .with_experience(experience, experience_rx)
    .with_map(map_runtime, map_rx);
    // Clipboard (ADR-0021, ADR-0034 section 2.6): install the Shell helper sink before anything
    // clones the core's shared state. Without a helper every copy and read answers Unavailable.
    let mut core = clipboard::wire_clipboard(core, &opts).await;
    // A caller-supplied factory (tests of the shared fill code) wins over the flag.
    let policy = policy.or_else(|| match opts.fill_policy {
        cli::FillChoice::R0 => None,
        cli::FillChoice::Prefetch => {
            let cfg = gorca_mirror::fill::PrefetchConfig {
                shell_dump: opts.shell_dump,
            };
            let f: PolicyFactory =
                Arc::new(move || Box::new(gorca_mirror::fill::FocusPrefetch::new(cfg)));
            Some(f)
        }
    });
    if let Some(p) = policy {
        core = core.with_fill_policy(p);
    }
    // The plugin runtime's key-down hook: the keyboard pump arms it, the runtime registers its
    // scopes with it (an empty hub costs one atomic read per key).
    let prewake = Arc::new(plugins::Prewake::default());
    // Extensions first: their commands must be known before the settings are compiled.
    // The first-party extensions' message catalogs: registered up front from the embedded copies.
    // They are built-in namespaces: the files next to a WASM component never replace them.
    ext_gnome_shell::register_catalogs();
    ext_vte::register_catalogs();
    let ext_probe = (!safe_mode
        && opts
            .ext_dir
            .as_ref()
            .is_some_and(|d| !d.as_os_str().is_empty()))
    .then(|| liveness.lane(liveness::LaneId::Ext));
    let (mut core, shell_in_host, terminal_in_host, ext_stats, ext_states) = if safe_mode {
        (core, false, false, None, ExtStateSource::default())
    } else {
        wire::wire_ext(core, &opts, ext_probe).await
    };
    // The terminal policy (ADR-0008 amendment 1): the `ext-vte` WASM component when the extension
    // host loaded it, else the native build of the same source behind the core's `TermProvider`.
    // They are exclusive, so the gates exercise the one the log line names.
    if terminal_in_host {
        tracing::info!("terminal policy: ext-vte WASM component");
    } else {
        tracing::info!("terminal policy: ext-vte native build");
        core = core.with_term_provider(Arc::new(terminal_policy::NativeTerminal::default()));
    }
    // The Shell's presentation policy (ADR-0008 amendment 1): the `ext-gnome-shell` WASM component
    // when the extension host loaded it, else the native build of the same source behind the
    // core's `AppPolicy` seam.
    if shell_in_host {
        tracing::info!("shell policy: ext-gnome-shell WASM component");
    } else {
        tracing::info!("shell policy: ext-gnome-shell native build");
        core = core.with_app_policy(Arc::new(shell_policy::ShellPolicy::default()));
    }
    let registry = core.connector_registrar(ConnectorId(1));
    let accesskit_registry = accesskit_enabled.then(|| core.connector_registrar(ConnectorId(2)));
    let epoch = core.epoch();
    let focused = core.focused_app();
    let atspi_state = AtspiState::default();
    let drain_probe = {
        let state = atspi_state.clone();
        liveness.lane_gated(
            liveness::LaneId::Drain,
            Arc::new(move || state.drain_ready()),
        )
    };

    // Control1 reads these cells without waking the Reader (ADR-0011): capture them before the
    // speech wiring consumes `core`, and share the read view / notifier with the config task.
    let profile_cell = core.profile_cell();
    let settings_cell = core.settings_cell();
    let control_read_view = Arc::new(ArcSwap::from_pointee(control::ControlReadView::default()));
    let control_changed = Arc::new(control::ChangedNotifier::new());
    // Control1 content edits (keymap, dictionaries, symbols) are serialized by the config task.
    let (content_tx, content_rx) = mpsc::channel(16);
    let viewer_gate = core.viewer_gate();
    // B-5: in the lane arms the key input and the speech lane get their own thread and runtime;
    // in arm (a) the handles are `None` and `placed_on` leaves the tasks where they are.
    let mut lanes = LaneRuntimes::start(opts.topology)?;
    let mut lane_handle: Option<SpeechHandle> = None;
    let core = if opts.shadow {
        // B-1 PW-11: beside the user's real screen reader gorca only reads. Speech goes to the
        // core's null sink, and nothing grabs keys or takes the Orca identity.
        tracing::info!("shadow mode: read-only, no speech, no keyboard, no event registration");
        core
    } else {
        let speech_probe = liveness.lane(liveness::LaneId::Speech);
        let speech = tasks.placed_on(lanes.speech(), |t| {
            wire::wire_speech(t, &opts, &epoch, Some(speech_probe))
        });
        let speech_for_keys = speech.clone();
        lane_handle = Some(speech.clone());
        let mut core = core.with_speech(Arc::new(LaneOut(speech)));
        // Cues are speech-server messages (ADR-0033): the sink hands them to the same lane, so
        // they follow the active backend, failover and the epoch rule. Off: the silent sink.
        if !opts.no_cues {
            core = core.with_cues(Arc::new(gorca_speech::SpeechCueSink::new(
                speech_for_keys.clone(),
            )));
        }
        let senders = core.reader_senders();
        wire::wire_text(&mut tasks, &speech_for_keys, senders.text_io.clone());
        let links = core.lane_links();
        // Settings first: the keymap must be in place before the first key is classified.
        if let Some(requests) = core.take_config_requests() {
            wire::wire_config(
                &mut tasks,
                &opts,
                &shutdown,
                Arc::clone(&links),
                senders.control.clone(),
                requests,
                speech_for_keys.clone(),
                ext_states,
                Arc::clone(&control_read_view),
                (*control_changed).clone(),
                content_rx,
            );
        }
        let keyboard_wired =
            !opts.no_keyboard && opts.impersonate_orca && opts.session_address.is_some();
        let input_probe = keyboard_wired.then(|| liveness.lane(liveness::LaneId::Input));
        let (core, braille_in) = wire::wire_braille(
            core,
            &mut tasks,
            &shutdown,
            senders.braille.clone(),
            opts.braille_helper.as_deref(),
        );
        let (grabs, grab_control) = (core.grab_requests(), core.grab_sender());
        tasks.placed_on(lanes.input(), |t| {
            wire::wire_input(
                t,
                &opts,
                &shutdown,
                &epoch,
                speech_for_keys,
                senders,
                links,
                grabs,
                grab_control,
                Arc::clone(&prewake),
                input_probe,
                braille_in,
            );
        });
        core
    };
    let core = wire::wire_pointer(core, &opts, &mut tasks, &shutdown).await;
    let core = wire_sources::wire_sources(core, accesskit_enabled);
    let core = wire::wire_present_log(core, &opts, &atspi_state);
    let core = if safe_mode {
        core
    } else {
        wire_plugins(core, &opts, Arc::clone(&prewake)).await
    };
    let mut web_bridge: Option<Arc<dyn gorca_doc_source_api::ActivationBridge>> = None;
    if webbridge_enabled {
        if let Some(dir) = opts.runtime_dir.as_deref() {
            let socket = gorca_webbridge::default_socket_path(dir);
            match gorca_webbridge::Bridge::bind(
                gorca_webbridge::BridgeConfig::new(socket).with_enabled(true),
            ) {
                Ok((handle, actor)) => {
                    let wb_shutdown = shutdown.child_token();
                    tasks.spawn("webbridge", async move {
                        if let Err(e) = actor.run(wb_shutdown).await {
                            tracing::warn!(error = ?e, "web bridge actor stopped");
                        }
                    });
                    web_bridge = Some(Arc::new(handle));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "web bridge socket unavailable; dispatch is off");
                }
            }
        } else {
            tracing::warn!("webbridge.enabled is on but there is no runtime directory");
        }
    }
    let mut core = wire::wire_web(core, &opts, &atspi_state, web_bridge);
    if let Some(f) = on_ready {
        f(DaemonProbe::new(core.mirrors(), atspi_state.clone()));
    }
    wire::wire_atspi(
        &mut tasks,
        &opts,
        focused,
        registry,
        atspi_state,
        Some(drain_probe),
        &shutdown,
    );
    let accesskit_state = accesskit_enabled.then(AccessKitState::default);
    if let (Some(socket), Some(accesskit_registry), Some(accesskit_state)) = (
        accesskit_socket,
        accesskit_registry,
        accesskit_state.clone(),
    ) {
        wire::wire_accesskit(
            &mut tasks,
            socket,
            accesskit_registry,
            accesskit_state,
            &shutdown,
        );
    }

    // Liveness, counters and the daemon-request handler (diagnostics, leaving safe mode).
    let core_stats = core.stats();
    let fact_engine = core.fact_engine();
    let speech_handle = lane_handle.clone();
    let verdicts = liveness.verdicts();
    let stats_text: liveness::StatsFn = {
        let cs = Arc::clone(&core_stats);
        let sh = speech_handle.clone();
        let v = verdicts.clone();
        let ext = ext_stats.clone();
        let facts = fact_engine.clone();
        let ak = accesskit_state.clone();
        let repr = repr_counters.clone();
        let exp = exp_counters.clone();
        Arc::new(move || {
            let speech = sh.as_ref().map(SpeechHandle::stats);
            format!(
                "core={:?} speech={:?} lanes={} ext={} facts={} accesskit={} repr={} exp={}",
                cs.snapshot(),
                speech.unwrap_or_default(),
                v.text(),
                ext_counters_extra(ext.as_ref()).replace('\n', " "),
                facts.counters_extra().replace('\n', " "),
                accesskit_counters_extra(ak.as_ref()).replace('\n', " "),
                repr.counters_extra().replace('\n', " "),
                exp.counters_extra().replace('\n', " ")
            )
        })
    };
    liveness = liveness.with_stats(stats_text);
    let counters_snapshot: counters::SnapshotFn = {
        let cs = Arc::clone(&core_stats);
        let sh = speech_handle.clone();
        let v = verdicts.clone();
        let ext = ext_stats.clone();
        let facts = fact_engine.clone();
        let ak = accesskit_state.clone();
        let repr = repr_counters.clone();
        let exp = exp_counters.clone();
        Arc::new(move || {
            let speech = sh.as_ref().map(SpeechHandle::stats).unwrap_or_default();
            let mut extra = ext_counters_extra(ext.as_ref());
            extra.push_str(&facts.counters_extra());
            extra.push_str(&accesskit_counters_extra(ak.as_ref()));
            extra.push_str(&repr.counters_extra());
            extra.push_str(&exp.counters_extra());
            counters::render(
                state::now_unix_ms(),
                &cs.snapshot(),
                &speech,
                &v.text(),
                &extra,
            )
        })
    };
    let restart_requested = Arc::new(AtomicBool::new(false));
    let diag_wiring = match (&opts.layout.state_dir, &opts.layout.config_dir) {
        (Some(s), Some(c)) => Some(DiagWiring {
            state_dir: s.clone(),
            config_dir: c.clone(),
            home: opts.home.clone(),
            version_env: opts.version_env.clone(),
        }),
        _ => None,
    };
    // Control1 (ADR-0011): a dedicated session-bus connection; off in shadow mode and without a
    // session bus, and non-fatal when another process owns the name.
    control::wire_control(
        &mut tasks,
        &opts,
        control::ControlSurface {
            profile_cell,
            settings: settings_cell,
            read_view: control_read_view,
            changed: control_changed,
            control: core.reader_senders().control.clone(),
            speech: speech_handle.clone(),
            counters: Arc::clone(&counters_snapshot),
            diag: diag_wiring.clone(),
            layout: opts.layout.clone(),
            safe_mode,
            restart_requested: Arc::clone(&restart_requested),
            shutdown: shutdown.clone(),
            content: Some(content_tx),
            plugin_env: match (
                opts.plugins.user_dir.as_ref(),
                opts.plugins.trust_file.as_ref(),
                opts.plugins.first_party_dir.as_ref(),
            ) {
                (Some(user), Some(trust), Some(first)) => Some(gorca_plugin_host::admin::Env {
                    user_dir: user.clone(),
                    trust_file: trust.clone(),
                    first_party_dir: first.clone(),
                    today: gorca_plugin_host::admin::today(),
                }),
                _ => None,
            },
            viewer_gate,
        },
    )
    .await;
    if let Some(rx) = core.take_daemon_requests() {
        let control = core.reader_senders().control.clone();
        let snapshot = Arc::clone(&counters_snapshot);
        let session = Some(Arc::clone(&session_cell));
        let restart = Arc::clone(&restart_requested);
        let notify = notifier.clone();
        let token = shutdown.clone();
        tasks.spawn(
            "daemon-requests",
            serve_daemon_requests(
                rx,
                control,
                snapshot,
                diag_wiring,
                session,
                opts.session_address.clone(),
                opts.settings_bin.clone(),
                safe_mode,
                onboarding_host,
                token,
                restart,
                notify,
            ),
        );
    }
    let counters_path = state_dir.as_ref().map(|d| d.join("counters.toml"));
    let counter_token = shutdown.child_token();
    tasks.spawn(
        "counters",
        counters::run_writer(counters_path, counters_snapshot, counter_token),
    );
    // M2 test knob: GORCA_TEST_NO_LIVENESS=1 drops the probe handles and spawns neither the round
    // task nor the backstop thread, giving the same-tree no-probe baseline for the p99 A/B.
    let liveness_stop = if opts.test_no_liveness {
        None
    } else {
        Some(liveness.spawn(&mut tasks, &shutdown))
    };

    notifier.ready();
    tracing::info!(
        workers = std::thread::available_parallelism().map_or(1, usize::from),
        speech = ?opts.speech,
        topology = opts.topology.name(),
        safe_mode,
        "gorca started"
    );

    // Task supervisor: the core future and the daemon's TaskSet are watched together.
    let mut fatal: Option<(&'static str, CrashKind, bool)> = None;
    let core_result = {
        let mut core_fut = Box::pin(core.run(shutdown.clone()));
        loop {
            tokio::select! {
                biased;
                r = &mut core_fut => break Some(r),
                r = tasks.join_next(), if !tasks.is_empty() => {
                    if let Some(rep) = r {
                        match rep.exit {
                            TaskExit::Panicked => {
                                fatal = Some((rep.name, CrashKind::TaskPanic, true));
                                break None;
                            }
                            TaskExit::Completed
                                if !shutdown.is_cancelled() && is_core_task(rep.name) =>
                            {
                                fatal = Some((rep.name, CrashKind::TaskPanic, false));
                                break None;
                            }
                            TaskExit::Completed | TaskExit::Cancelled => {
                                tracing::debug!(task = rep.name, "task finished");
                            }
                        }
                    }
                }
            }
        }
    };
    tracing::info!(stats = ?core_stats.snapshot(), "core");
    if let Some(h) = &lane_handle {
        tracing::info!(stats = ?h.stats(), "speech lane");
    }

    let exit = if let Some((name, kind, panicked)) = fatal {
        let vtext = verdicts.text();
        let stats = {
            let s = speech_handle.as_ref().map(SpeechHandle::stats);
            format!(
                "core={:?} speech={:?}",
                core_stats.snapshot(),
                s.unwrap_or_default()
            )
        };
        let message = if panicked {
            None
        } else {
            Some("core task exited unexpectedly")
        };
        let ctx = crash::ReportContext {
            lane: Some(name),
            message,
            stats: Some(&stats),
            verdicts: Some(&vtext),
        };
        if let Some(path) = crash::write_report(state_dir.as_deref(), kind, &ctx) {
            tracing::error!(task = name, path = %path.display(), "core task failed; crash report written");
        }
        shutdown.cancel();
        RunExit::Crash
    } else {
        match core_result.unwrap_or(Err(CoreError::Lane("core future disappeared".to_owned()))) {
            Ok(()) => {
                if restart_requested.load(Ordering::Acquire) {
                    RunExit::Restart
                } else {
                    RunExit::Clean
                }
            }
            Err(e) => {
                let vtext = verdicts.text();
                let stats = format!("core={:?}", core_stats.snapshot());
                let (kind, lane, message) = match &e {
                    CoreError::ReaderLaneDied => (
                        CrashKind::ReaderLane,
                        None,
                        Some("the reader lane died after repeated panics"),
                    ),
                    CoreError::TaskPanicked(name) => (CrashKind::TaskPanic, Some(*name), None),
                    CoreError::Lane(_) => (
                        CrashKind::StartupFatal,
                        None,
                        Some("core lane could not start"),
                    ),
                };
                let ctx = crash::ReportContext {
                    lane,
                    message,
                    stats: Some(&stats),
                    verdicts: Some(&vtext),
                };
                if let Some(path) = crash::write_report(state_dir.as_deref(), kind, &ctx) {
                    tracing::error!(error = %e, path = %path.display(), "core failed; crash report written");
                }
                shutdown.cancel();
                RunExit::Crash
            }
        }
    };

    if exit != RunExit::Crash {
        session_phase(&session_cell, state::Phase::Stopping);
    }
    shutdown.cancel();
    let reports = tasks.shutdown(SHUTDOWN_GRACE).await;
    for r in &reports {
        tracing::debug!(task = r.name, exit = ?r.exit, "task finished");
    }
    if let Some(stop) = liveness_stop {
        let _ = tokio::task::spawn_blocking(move || stop.stop()).await;
    }
    if exit != RunExit::Crash {
        session_finish_clean(&session_cell);
    }
    // The lane threads outlive their tasks; end them now (joining blocks, so off the workers).
    let _ = tokio::time::timeout(
        SHUTDOWN_GRACE,
        tokio::task::spawn_blocking(move || lanes.stop()),
    )
    .await;
    tracing::info!("gorca stopped");
    Ok(exit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_is_multi_threaded() {
        let rt = build_runtime().unwrap();
        let metrics = rt.metrics();
        assert_eq!(
            metrics.num_workers(),
            std::thread::available_parallelism().map_or(1, usize::from)
        );
    }

    #[test]
    fn notices_are_plain_sentences() {
        assert_eq!(
            notice_text(FailoverNotice::Fallback {
                from: "voicego",
                to: "speech-dispatcher"
            }),
            "voicego unavailable, using speech-dispatcher"
        );
    }

    /// The shipped default theme (`packaging/sounds/default`) holds a short WAV for every cue: a
    /// theme that lacks one plays silence for it (the add-on keys cue is the only signal that the
    /// arrows went to the page), so a new `CueId` must come with its file.
    #[test]
    fn the_default_theme_has_a_short_wav_for_every_cue() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/sounds/default");
        let (found, cues) = resolve_sound_theme(&[dir.canonicalize().unwrap()]).expect("theme");
        let all: Vec<_> = gorca_output_api::CueId::kinds().collect();
        assert_eq!(cues, all, "{found:?}");
        let names: Vec<_> = gorca_output_api::CueId::theme_names().collect();
        let mut unique = names.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), names.len(), "theme names must be unique");
        for c in gorca_output_api::CueId::kinds() {
            let bytes = std::fs::read(found.join(format!("{}.wav", c.name()))).unwrap();
            assert_eq!(&bytes[..4], b"RIFF", "{c:?}");
            assert_eq!(&bytes[8..12], b"WAVE", "{c:?}");
            // 44-byte header, 16-bit mono 44.1 kHz: under 300 ms is under 26 460 bytes of data.
            let data = &bytes[44..];
            assert!(
                !data.is_empty() && data.len() < 26_460 && data.len() % 2 == 0,
                "{c:?}: {} data bytes",
                data.len()
            );
            let mut peak = 0u32;
            let mut sum_sq = 0u128;
            let samples = data.len() / 2;
            for pair in data.as_chunks::<2>().0 {
                let v = i32::from(i16::from_le_bytes(*pair));
                let a = v.unsigned_abs();
                peak = peak.max(a);
                sum_sq += u128::from(a) * u128::from(a);
            }
            let rms = (sum_sq / u128::try_from(samples).unwrap_or(1)).isqrt();
            assert!(peak > 500 && peak < 32_000, "{c:?}: peak {peak}");
            assert!(rms > 100 && rms <= u128::from(peak), "{c:?}: rms {rms}");
        }
    }

    #[test]
    fn the_sound_theme_is_the_first_directory_with_any_cue_and_lists_what_it_has() {
        use gorca_output_api::CueId;
        let root = std::env::temp_dir().join(format!("gd-theme-{}", std::process::id()));
        let (partial, full) = (root.join("partial"), root.join("full"));
        std::fs::create_dir_all(&partial).unwrap();
        std::fs::create_dir_all(&full).unwrap();
        std::fs::write(partial.join("boundary.wav"), b"x").unwrap();
        for c in CueId::kinds() {
            std::fs::write(full.join(format!("{}.wav", c.name())), b"x").unwrap();
        }
        let dirs = [
            std::path::PathBuf::from("relative"),
            root.join("missing"),
            partial.clone(),
            full.clone(),
        ];
        // An old theme with one cue is used as it is: its cue plays, the others stay silent.
        assert_eq!(
            resolve_sound_theme(&dirs),
            Some((partial, vec![CueId::Boundary]))
        );
        assert_eq!(
            resolve_sound_theme(&dirs[3..]),
            Some((full, CueId::kinds().collect()))
        );
        assert_eq!(resolve_sound_theme(&dirs[..2]), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn speech_plan_follows_the_flag() {
        let mut o = Options::default();
        assert_eq!(speech_plan(&o).0.len(), 2);
        assert_eq!(speech_plan(&o).1, FailoverMode::Auto);
        o.speech = SpeechMode::Ssip;
        let (b, m) = speech_plan(&o);
        assert_eq!((b.len(), m), (1, FailoverMode::Only(0)));
        assert_eq!(b[0].name(), "speech-dispatcher");
        o.speech = SpeechMode::Voicego;
        assert_eq!(speech_plan(&o).0[0].name(), "voicego");
    }

    /// The daemon must survive a missing a11y bus and a missing speech service, and stop on
    /// request.
    #[test]
    fn run_survives_missing_services_and_stops_on_cancel() {
        let rt = build_runtime().unwrap();
        rt.block_on(async {
            let token = CancellationToken::new();
            let opts = Options::isolated(
                "unix:path=/nonexistent/gorca-a11y",
                "unix:path=/nonexistent/gorca-session",
                std::path::Path::new("/nonexistent/voicego.sock"),
                std::path::Path::new("/nonexistent/speechd.sock"),
            );
            let h = tokio::spawn(run_with(opts, token.clone()));
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(!h.is_finished(), "the daemon stays up without its services");
            token.cancel();
            let r = tokio::time::timeout(Duration::from_secs(5), h).await;
            assert!(matches!(r, Ok(Ok(Ok(())))), "{r:?}");
        });
    }

    /// `gorca.quit` writes `stopping`, asks systemd to stop the unit and cancels shutdown without
    /// asking for a restart (unlike `LeaveSafeMode`).
    #[tokio::test]
    async fn quit_request_stops_cleanly_without_restart() {
        let (tx, rx) = mpsc::channel(1);
        let (control, _control_rx) = mpsc::channel(1);
        let snapshot: counters::SnapshotFn = Arc::new(String::new);
        let session: SessionCell = Arc::new(Mutex::new(state::Session {
            path: None,
            record: state::SessionRecord::default(),
        }));
        let shutdown = CancellationToken::new();
        let restart = Arc::new(AtomicBool::new(false));
        let serve = tokio::spawn(serve_daemon_requests(
            rx,
            control,
            snapshot,
            None,
            Some(Arc::clone(&session)),
            None,
            None,
            false,
            None,
            shutdown.clone(),
            Arc::clone(&restart),
            notify::Notifier::noop(),
        ));
        tx.send(DaemonRequest::Quit).await.unwrap();
        let done = tokio::time::timeout(Duration::from_secs(2), serve).await;
        assert!(matches!(done, Ok(Ok(()))), "{done:?}");
        assert!(shutdown.is_cancelled());
        assert!(!restart.load(Ordering::Acquire), "quit must not restart");
        let phase = session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .record
            .phase;
        assert_eq!(phase, state::Phase::Stopping);
    }
}

#[cfg(test)]
mod capital_tests {
    use super::capital_pitch_delta;

    #[test]
    fn the_capital_change_is_two_wire_units_per_pitch_step_and_stays_in_range() {
        assert_eq!(capital_pitch_delta(0), 0);
        assert_eq!(capital_pitch_delta(30), 60);
        assert_eq!(capital_pitch_delta(50), 100);
        assert_eq!(capital_pitch_delta(100), 100);
    }
}

/// Run a parsed `gorca ctl` command: `(exit_code, stdout, stderr)`.
pub fn run_ctl(cmd: CtlCmd, session_address: Option<&str>) -> (i32, String, String) {
    ctl_cli::run(cmd, session_address)
}

/// Parse `gorca ctl` arguments after the `ctl` keyword.
pub fn parse_ctl(args: Vec<String>) -> Result<CtlCmd, CliError> {
    ctl_cli::parse(args)
}

/// `gorca settings [page]`: `(exit_code, stdout, stderr)`.
pub fn run_settings(
    page: Option<&str>,
    session_address: Option<&str>,
    settings_bin: Option<&std::path::Path>,
) -> (i32, String, String) {
    ctl_cli::run_settings(page, session_address, settings_bin)
}
