// SPDX-License-Identifier: GPL-3.0-or-later
//! Subsystem wiring: one additive `wire_*` function per subsystem (phase-2 plan CF-2).
//!
//! Each function spawns its tasks on the shared [`TaskSet`] and returns what later wiring steps
//! need. `run_with` only calls them in order, so a milestone adds a function and one call site
//! without editing the others.

use std::sync::Arc;

use arc_swap::ArcSwap;

use gorca_connector_api::AppRegistrar;
use gorca_connector_atspi::{AtspiOptions, AtspiState};
use gorca_core::{ConfigRequest, ControlMsg, ReaderSenders};
use gorca_input_api::{GrabSet, KeySource, KeySourceCtx, LaneLinks, key_channel};
use gorca_input_mutter::MutterKeySource;
use gorca_rt::{CancellationToken, Clock, EpochCell, FocusedApp, ProbeLane, TaskSet, mpsc, watch};
use gorca_speech::{FailoverClient, FailoverConfig, LaneConfig, SpeechHandle, SpeechLane};

use crate::config_task::{ConfigSource, ConfigTask, ExtStateSource};
use crate::control::{ChangedNotifier, ControlReadView};
use crate::input::{forward_notices, pump_keys};
use crate::{Options, announce_notices, speech_plan, supervise_connector};
use gorca_core::Core;

/// Speech: the failover client under the speech lane, plus the failover-notice announcer.
pub(crate) fn wire_speech(
    tasks: &mut TaskSet,
    opts: &Options,
    epoch: &Arc<EpochCell>,
    probe: Option<ProbeLane>,
) -> SpeechHandle {
    let (backends, mode) = speech_plan(opts);
    let (client, notices) = FailoverClient::spawn(
        tasks,
        backends,
        FailoverConfig {
            mode,
            ..FailoverConfig::default()
        },
    );
    let speech = SpeechLane::spawn(
        tasks,
        Arc::clone(epoch),
        Box::new(client),
        LaneConfig {
            probe,
            ..LaneConfig::default()
        },
    );
    tasks.spawn(
        "speech-notices",
        announce_notices(notices, speech.clone(), Arc::clone(epoch)),
    );
    speech
}

/// Text (ADR-0007): the speech lane's `Started`/`Ended`/`Stopped` reports of say-all chunks reach
/// the Reader as `TextMsg::Progress`, which say-all follows to keep its look-ahead full. Both
/// channels are bounded; the forwarder waits for room instead of dropping.
pub(crate) fn wire_text(
    tasks: &mut TaskSet,
    speech: &SpeechHandle,
    text_io: mpsc::Sender<gorca_core::TextMsg>,
) {
    let (tx, mut rx) = mpsc::channel::<gorca_speech::LaneProgress>(256);
    speech.set_progress(tx);
    tasks.spawn("text-progress", async move {
        // A report is awaited, not dropped, when the Reader's queue is momentarily full: say-all
        // keeps its book from them. The wait is bounded; the reading's watchdog covers the rest.
        while let Some(p) = rx.recv().await {
            let msg = gorca_core::TextMsg::Progress(p);
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(1), text_io.send(msg)).await;
        }
    });
}

/// Settings (ADR-0005 7): load `gorca.toml`, publish the keymap and lane settings, tell the
/// Reader, watch the file and serve `settings.reload` / `settings.save`. Runs without a path
/// too (built-in defaults), so the Reader always gets its startup configuration.
#[allow(clippy::too_many_arguments)] // one linear wiring signature
pub(crate) fn wire_config(
    tasks: &mut TaskSet,
    opts: &Options,
    shutdown: &CancellationToken,
    links: Arc<LaneLinks>,
    control: mpsc::Sender<ControlMsg>,
    requests: mpsc::Receiver<ConfigRequest>,
    speech: SpeechHandle,
    ext_states: ExtStateSource,
    read_view: Arc<ArcSwap<ControlReadView>>,
    changed: ChangedNotifier,
    content: mpsc::Receiver<crate::content::ContentEdit>,
) {
    let task = ConfigTask {
        source: ConfigSource {
            path: opts.config_path.clone(),
            ext_dir: if opts.safe_mode {
                None
            } else {
                opts.ext_dir.clone()
            },
            ext_states: {
                let mut s = ext_states;
                s.trust_file.clone_from(&opts.plugins.trust_file);
                s
            },
            overrides: opts.platform.clone(),
            no_probe: opts.no_probe,
            safe_mode: opts.safe_mode,
        },
        links,
        control,
        requests,
        speech: Some(speech),
        env_language: opts.env_language.clone(),
        read_view,
        changed,
        content: Some(content),
    };
    tasks.spawn("config", task.run(shutdown.clone()));
}

/// Pointer emulation (ADR-0025): a client of the GNOME Shell helper on its own session-bus
/// connection. Its availability gates the keypad mouse chords; the `mouse.*` commands run on it.
/// Stays off without keyboard monitoring (the keys are the point), in shadow mode, with
/// `--no-pointer`, or when the connection cannot be made (the gate then stays closed and the
/// keypad types). On shutdown the actor releases any held button before the connection goes.
pub(crate) async fn wire_pointer(
    core: Core,
    opts: &Options,
    tasks: &mut TaskSet,
    shutdown: &CancellationToken,
) -> Core {
    if opts.no_pointer || opts.shadow || opts.no_keyboard {
        return core;
    }
    let Some(address) = opts.session_address.clone() else {
        return core;
    };
    gorca_rt::guard::check(&address);
    let built = async {
        zbus::connection::Builder::address(address.as_str())?
            .max_queued(gorca_dbus::MAX_QUEUED)
            // Above the client's own call deadlines and its late-answer cap.
            .method_timeout(std::time::Duration::from_secs(10))
            .build()
            .await
    };
    let deadline =
        gorca_rt::Deadline(std::time::Instant::now() + std::time::Duration::from_secs(5));
    let conn = match gorca_rt::with_deadline(deadline, built).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "pointer: cannot connect to the session bus; mouse emulation is off");
            return core;
        }
        Err(_) => {
            tracing::warn!("pointer: the session bus did not answer; mouse emulation is off");
            return core;
        }
    };
    let (client, actor) = gorca_shell_helper::ShellHelperClient::start(conn);
    let client = Arc::new(client);
    let stop = Arc::clone(&client);
    let token = shutdown.child_token();
    tasks.spawn("pointer", async move {
        token.cancelled().await;
        // Release first, then let the actor finish its best-effort PointerRelease.
        stop.shutdown();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), actor).await;
    });
    core.with_pointer(client)
}

/// Keyboard monitoring: the Mutter key source, the input lane's pump into the Reader, and the
/// notices to the user. Stays off unless the daemon impersonates Orca (ID-1) and knows the
/// session bus.
#[allow(clippy::too_many_arguments)]
pub(crate) fn wire_input(
    tasks: &mut TaskSet,
    opts: &Options,
    shutdown: &CancellationToken,
    epoch: &Arc<EpochCell>,
    speech: SpeechHandle,
    senders: ReaderSenders,
    links: Arc<LaneLinks>,
    grabs: watch::Receiver<GrabSet>,
    grab_control: Arc<watch::Sender<GrabSet>>,
    prewake: Arc<crate::plugins::Prewake>,
    probe: Option<ProbeLane>,
) {
    if opts.no_keyboard {
        tracing::info!("keyboard monitoring disabled (--no-keyboard)");
    } else if opts.impersonate_orca && opts.session_address.is_none() {
        tracing::warn!("keyboard monitoring needs a session bus address; it stays off");
    } else if let (true, Some(session_address)) =
        (opts.impersonate_orca, opts.session_address.clone())
    {
        // ID-1: Mutter only authorises the owner of org.gnome.Orca.KeyboardMonitor. The name is
        // requested without queueing, so a running Orca is never displaced.
        let (sink, keys) = key_channel();
        let (notice_tx, notice_rx) = mpsc::channel(8);
        let source = Box::new(
            MutterKeySource::new(session_address)
                .with_links(Arc::clone(&links))
                .with_notices(notice_tx),
        );
        let ctx = KeySourceCtx {
            sink,
            grabs,
            shutdown: shutdown.child_token(),
            clock: Clock::System,
        };
        tasks.spawn("keyboard-source", async move {
            if let Err(e) = source.run(ctx).await {
                tracing::warn!(error = %e, "keyboard source ended");
            }
        });
        tasks.spawn(
            "key-pump",
            pump_keys(
                keys,
                senders.clone(),
                links,
                Arc::clone(epoch),
                speech,
                grab_control,
                prewake,
                probe,
                shutdown.child_token(),
            ),
        );
        tasks.spawn(
            "key-notices",
            forward_notices(notice_rx, senders, shutdown.child_token()),
        );
    } else {
        tracing::info!(
            "keyboard monitoring is off: it needs org.gnome.Orca.KeyboardMonitor, which is only \
             requested with --impersonate-orca"
        );
    }
}

/// The AT-SPI connector, supervised: restarted with backoff while the rest keeps running.
pub(crate) fn wire_atspi(
    tasks: &mut TaskSet,
    opts: &Options,
    focused: Arc<FocusedApp>,
    registry: AppRegistrar,
    state: AtspiState,
    probe: Option<ProbeLane>,
    shutdown: &CancellationToken,
) {
    // Graceful: the connector restores `org.a11y.Status` (ID-5) after it sees the shutdown. A
    // plain `spawn` drops the future on cancel, so that cleanup never ran.
    tasks.spawn_graceful(
        "atspi-connector",
        supervise_connector(
            AtspiOptions {
                a11y_address: opts.a11y_address.clone(),
                session_address: opts.session_address.clone(),
                enable_accessibility: !opts.no_enable,
                register_events: !opts.shadow,
                focused: Some(focused),
                shadow: opts.shadow,
                probe,
            },
            state,
            registry,
            shutdown.clone(),
        ),
    );
}

/// Browse mode (M7a): web documents are mirrored through AT-SPI sources made by the factory over
/// the connector's bus names and paths. Off in shadow mode (read-only) and without a runtime
/// directory (the sockets of browsers live there).
pub(crate) fn wire_web(
    core: gorca_core::Core,
    opts: &Options,
    state: &AtspiState,
) -> gorca_core::Core {
    if opts.shadow {
        return core;
    }
    let Some(dir) = opts.runtime_dir.clone() else {
        tracing::warn!("no runtime directory: browse mode stays off");
        return core;
    };
    let resolver = Arc::new(AtspiResolver {
        labels: state.labels(),
        state: state.clone(),
    });
    let factory = gorca_doc_source_atspi::AtspiDocSourceFactory::new(resolver, dir);
    core.with_web(Arc::new(factory))
}

/// The factory's view of the connector: bus names, object paths and the a11y bus address.
struct AtspiResolver {
    labels: gorca_connector_atspi::AtspiLabels,
    state: AtspiState,
}

impl gorca_doc_source_atspi::PathResolver for AtspiResolver {
    fn bus_of(&self, app: gorca_model::AppId) -> Option<Arc<str>> {
        self.labels.bus_of(app)
    }

    fn path_of(&self, key: gorca_model::NodeKey) -> Option<Arc<str>> {
        self.labels.path_of(key)
    }

    fn a11y_address(&self) -> Option<String> {
        self.state.a11y_address()
    }
}

/// B-1 PW-10: `--bench-present-log=<path>` (the only way to turn it on) records every node
/// presentation as a JSON line. The object paths come from the connector's path table through
/// [`PathLabels`]; the core never sees them. Passive: unset means nothing happens, and an
/// unwritable file only costs the log.
pub(crate) fn wire_present_log(
    core: gorca_core::Core,
    opts: &Options,
    state: &AtspiState,
) -> gorca_core::Core {
    let Some(path) = &opts.present_log else {
        return core;
    };
    let labels = Arc::new(PathLabels(state.labels()));
    match gorca_core::PresentLog::to_file(path, labels) {
        Ok(log) => core.with_present_log(log),
        Err(e) => {
            tracing::warn!(error = %e, path = %path.display(), "presentation log not opened");
            core
        }
    }
}

/// The name of the Shell policy extension (its manifest's `name`).
const SHELL_EXT: &str = "ext-gnome-shell";
const TERMINAL_EXT: &str = "ext-vte";

/// Extensions (M5, ADR-0001 section 10): load `--ext-dir`, merge the extensions' commands into the
/// keymap registry and hand the host to the core. Must run before the settings are compiled (the
/// config task), so that `ext.*` names in the user's keymap resolve. Nothing here can fail the
/// daemon: a missing directory, a broken manifest or a component that does not compile is logged
/// and skipped, and a panic while loading costs only the extensions.
///
/// Returns the core and whether the Shell policy component (`ext-gnome-shell`) was loaded, so the
/// caller installs the native build only when it was not.
pub(crate) async fn wire_ext(
    core: gorca_core::Core,
    opts: &Options,
    probe: Option<ProbeLane>,
) -> (
    gorca_core::Core,
    bool,
    bool,
    Option<Arc<gorca_ext_host::ExtStats>>,
    ExtStateSource,
) {
    let Some(dir) = opts.ext_dir.clone().filter(|d| !d.as_os_str().is_empty()) else {
        return (core, false, false, None, ExtStateSource::default());
    };
    // `extensions.disabled` (schema 4, Apply::Restart): skipped at start only; a change needs a
    // restart. A missing or malformed file loads as defaults (nothing disabled).
    let disabled: Vec<String> = match &opts.config_path {
        Some(p) => match tokio::fs::read_to_string(p).await {
            Ok(text) => {
                gorca_config::load(Some(&text), &gorca_config::Presets::builtin())
                    .settings
                    .extensions
                    .disabled
            }
            Err(_) => Vec::new(),
        },
        None => Vec::new(),
    };
    let states_dir = dir.clone();
    let nodes = core.mirrors();
    let settings = opts.ext_settings.clone();
    let native_shell = opts.shell_policy == crate::cli::ShellPolicyMode::Native;
    let native_terminal = opts.terminal_policy == crate::cli::ShellPolicyMode::Native;
    let test_trap = opts.test_plugin_trap;
    let built = tokio::task::spawn_blocking(move || {
        let mut b = gorca_ext_host::ExtHost::builder(nodes);
        if let Some(s) = settings {
            b = b.settings_file(s);
        }
        if test_trap {
            b = b.test_trap(true);
        }
        if native_shell {
            b = b.skip(SHELL_EXT);
        }
        if native_terminal {
            b = b.skip(TERMINAL_EXT);
        }
        for id in &disabled {
            b = b.skip(id);
        }
        if let Some(p) = probe {
            b = b.probe(p);
        }
        b.load_dir(&dir);
        let host = b.build();
        let (commands, problems) = host.commands();
        for p in problems {
            tracing::warn!("extension keymap: {p}");
        }
        if !commands.install() {
            tracing::warn!("extension commands were already installed");
        }
        host
    })
    .await;
    match built {
        Ok(host) => {
            let stats = host.stats_handle();
            let states = ExtStateSource::from_host(&states_dir, &host);
            let names: Vec<_> = host.extension_names().map(str::to_owned).collect();
            tracing::info!(extensions = ?names, "extensions loaded");
            let shell = names.iter().any(|n| n == SHELL_EXT);
            let terminal = names.iter().any(|n| n == TERMINAL_EXT);
            (
                core.with_ext(Arc::new(host)),
                shell,
                terminal,
                Some(stats),
                states,
            )
        }
        Err(e) => {
            tracing::error!("extension loading failed, running without extensions: {e}");
            let states = ExtStateSource {
                ext_toml: std::collections::BTreeMap::new(),
                host_faulted: true,
                trust_file: None,
            };
            (core, false, false, None, states)
        }
    }
}

/// The connector's `NodeKey` to `(bus, path)` table as the core's presentation-log labeller.
struct PathLabels(gorca_connector_atspi::AtspiLabels);

impl gorca_core::NodeLabel for PathLabels {
    fn label(&self, key: gorca_model::NodeKey) -> Option<(String, String)> {
        self.0
            .lookup(key)
            .map(|(bus, path)| (bus.to_string(), path.to_string()))
    }
}
