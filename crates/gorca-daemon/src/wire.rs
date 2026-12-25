// SPDX-License-Identifier: GPL-3.0-or-later
//! Subsystem wiring: one additive `wire_*` function per subsystem (phase-2 plan CF-2).
//!
//! Each function spawns its tasks on the shared [`TaskSet`] and returns what later wiring steps
//! need. `run_with` only calls them in order, so a milestone adds a function and one call site
//! without editing the others.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use arc_swap::ArcSwap;

use gorca_braille_brlapi::{BrailleEventSink, BrailleService};
use gorca_connector_accesskit::AccessKitState;
use gorca_connector_api::AppRegistrar;
use gorca_connector_atspi::{AtspiOptions, AtspiState};
use gorca_core::{BrailleMsg, ConfigRequest, ControlMsg, ReaderSenders};
use gorca_input_api::{
    BrailleInput, BrailleRouteEvent, GrabSet, KeySource, KeySourceCtx, LaneLinks, braille_channel,
    key_channel,
};
use gorca_input_mutter::MutterKeySource;
use gorca_output_api::{BrailleKey, BrailleLink, BrailleNotice, BrailleOut, CellRoute, PresentId};
use gorca_rt::{CancellationToken, Clock, EpochCell, FocusedApp, ProbeLane, TaskSet, mpsc, watch};
use gorca_speech::{FailoverClient, FailoverConfig, LaneConfig, SpeechHandle, SpeechLane};

use crate::config_task::{ConfigSource, ConfigTask, ExtStateSource};
use crate::control::{ChangedNotifier, ControlReadView};
use crate::input::{forward_notices, pump_input};
use crate::{Options, announce_notices, speech_plan, supervise_accesskit, supervise_connector};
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

/// Resolve `gorca-braille-helper` (ADR-0009 §8.2): `GORCA_BRAILLE_HELPER`, then the sibling of
/// `current_exe()`, then `<prefix>/libexec/gorca/gorca-braille-helper`.
#[must_use]
pub(crate) fn resolve_braille_helper_from(
    env: Option<&Path>,
    exe: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(p) = env {
        return Some(p.to_path_buf());
    }
    let exe = exe?;
    let dir = exe.parent()?;
    let sibling = dir.join("gorca-braille-helper");
    if sibling.is_file() {
        return Some(sibling);
    }
    let prefix = dir.parent()?;
    let libexec = prefix.join("libexec/gorca/gorca-braille-helper");
    libexec.is_file().then_some(libexec)
}

/// Resolve the helper path from the configured `GORCA_BRAILLE_HELPER` value and executable
/// location.
#[must_use]
pub(crate) fn resolve_braille_helper(env: Option<&Path>) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    resolve_braille_helper_from(env, exe.as_deref())
}

/// The daemon-side event sink: helper keys and routes enter the braille input channel for the
/// input lane; link states and notices enter the Reader's bounded braille channel.
struct DaemonBrailleSink {
    input: mpsc::Sender<BrailleInput>,
    reader: mpsc::Sender<BrailleMsg>,
}

impl BrailleEventSink for DaemonBrailleSink {
    fn key(&self, key: BrailleKey, driver: Option<Arc<str>>) -> bool {
        self.input
            .try_send(BrailleInput::Key {
                key,
                driver,
                at: Instant::now(),
            })
            .is_ok()
    }

    fn route(&self, present: PresentId, hit: CellRoute) -> bool {
        self.input
            .try_send(BrailleInput::Route(BrailleRouteEvent {
                present,
                hit,
                at: Instant::now(),
            }))
            .is_ok()
    }

    fn link(&self, link: BrailleLink) -> bool {
        self.reader.try_send(BrailleMsg::State(link)).is_ok()
    }

    fn notice(&self, notice: BrailleNotice) -> bool {
        self.reader.try_send(BrailleMsg::Notice(notice)).is_ok()
    }
}

/// Braille (ADR-0009 §6, §8): build the daemon-side `BrailleService`, route the Reader's
/// presentations to it and spawn its supervising driver on the shared task set. Returns the core
/// with the sink installed and the bounded input channel fed to [`wire_input`]. Call before
/// anything clones the core's shared state.
pub(crate) fn wire_braille(
    core: Core,
    tasks: &mut TaskSet,
    shutdown: &CancellationToken,
    reader_braille: mpsc::Sender<BrailleMsg>,
    braille_helper: Option<&Path>,
) -> (Core, mpsc::Receiver<BrailleInput>) {
    let (input_tx, input_rx) = braille_channel();
    let sink: Arc<dyn BrailleEventSink> = Arc::new(DaemonBrailleSink {
        input: input_tx,
        reader: reader_braille,
    });
    let (service, driver) = BrailleService::new(resolve_braille_helper(braille_helper), sink);
    // Graceful: on shutdown the driver closes the recorded helper child's stdin and kills only
    // that child after the grace period.
    tasks.spawn_graceful("braille", driver.run(shutdown.child_token()));
    let out: Arc<dyn BrailleOut> = service;
    (core.with_braille(out), input_rx)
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
#[allow(clippy::too_many_arguments)] // wiring: one handle per input source and sink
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
    braille: mpsc::Receiver<BrailleInput>,
) {
    let mut keys = None;
    if opts.no_keyboard {
        tracing::info!("keyboard monitoring disabled (--no-keyboard)");
    } else if opts.impersonate_orca && opts.session_address.is_none() {
        tracing::warn!("keyboard monitoring needs a session bus address; it stays off");
    } else if let (true, Some(session_address)) =
        (opts.impersonate_orca, opts.session_address.clone())
    {
        // ID-1: Mutter only authorises the owner of org.gnome.Orca.KeyboardMonitor. The name is
        // requested without queueing, so a running Orca is never displaced.
        let (sink, key_rx) = key_channel();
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
        keys = Some(key_rx);
        tasks.spawn(
            "key-notices",
            forward_notices(notice_rx, senders.clone(), shutdown.child_token()),
        );
    } else {
        tracing::info!(
            "keyboard monitoring is off: it needs org.gnome.Orca.KeyboardMonitor, which is only \
             requested with --impersonate-orca"
        );
    }
    // Braille input always runs, even without keyboard monitoring: both sources share this one
    // lane (modal idle/stall timers and the ACK sequence; MF-1).
    tasks.spawn(
        "input-pump",
        pump_input(
            keys,
            braille,
            senders,
            links,
            Arc::clone(epoch),
            speech,
            grab_control,
            prewake,
            probe,
            shutdown.child_token(),
        ),
    );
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

/// The AccessKit-tree connector, supervised like AT-SPI: restarted with backoff on failure while
/// the listener/session cleanup runs on shutdown (ADR-0014 section 10.2). Only called when
/// `sources.accesskit = true` and not in safe mode.
pub(crate) fn wire_accesskit(
    tasks: &mut TaskSet,
    socket: PathBuf,
    registry: AppRegistrar,
    state: AccessKitState,
    shutdown: &CancellationToken,
) {
    tasks.spawn_graceful(
        "accesskit-connector",
        supervise_accesskit(socket, state, registry, shutdown.clone()),
    );
}

/// Browse mode (M7a): web documents are mirrored through AT-SPI sources made by the factory over
/// the connector's bus names and paths. Off in shadow mode (read-only) and without a runtime
/// directory (the sockets of browsers live there).
pub(crate) fn wire_web(
    core: gorca_core::Core,
    opts: &Options,
    state: &AtspiState,
    bridge: Option<Arc<dyn gorca_doc_source_api::ActivationBridge>>,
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
    let mut factory = gorca_doc_source_atspi::AtspiDocSourceFactory::new(resolver, dir);
    if let Some(bridge) = bridge {
        factory = factory.with_activation_bridge(bridge);
    }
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

    fn remember_paths(&self, _app: gorca_model::AppId, nodes: &[(gorca_model::NodeKey, String)]) {
        self.labels.remember_paths(nodes);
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

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::{AppId, ConnectorId, LocalId, NodeKey};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gorca-wire-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn doc_source_paths_bridge_into_the_connector_locate_table() {
        let state = gorca_connector_atspi::AtspiState::default();
        let resolver = AtspiResolver {
            labels: state.labels(),
            state: state.clone(),
        };
        let app = AppId {
            connector: ConnectorId(1),
            serial: 9,
        };
        let path = "/org/a11y/atspi/accessible/4242";
        let key = NodeKey {
            app,
            local: gorca_dbus::drain::local_id(path),
        };
        gorca_doc_source_atspi::PathResolver::remember_paths(
            &resolver,
            app,
            &[(key, path.to_owned())],
        );
        assert_eq!(
            state.path_table().get(key).as_deref(),
            Some(path),
            "a doc-source node key resolves in the connector Locate table"
        );
        assert_eq!(
            gorca_doc_source_atspi::PathResolver::path_of(&resolver, key).as_deref(),
            Some(path),
            "Locate resolves the doc-source key through the same path lookup"
        );
        state.path_table().forget_app(app);
        assert!(state.path_table().get(key).is_none());
    }

    #[test]
    fn helper_resolution_prefers_env_then_sibling_then_libexec() {
        let dir = temp_dir("resolve");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("gorca");
        let env_path = dir.join("custom-helper");
        assert_eq!(
            resolve_braille_helper_from(Some(&env_path), Some(&exe)),
            Some(env_path)
        );
        assert_eq!(resolve_braille_helper_from(None, Some(&exe)), None);

        let sibling = bin.join("gorca-braille-helper");
        std::fs::write(&sibling, b"").unwrap();
        assert_eq!(resolve_braille_helper_from(None, Some(&exe)), Some(sibling));

        std::fs::remove_file(bin.join("gorca-braille-helper")).unwrap();
        let libexec = dir.join("libexec/gorca/gorca-braille-helper");
        std::fs::create_dir_all(libexec.parent().unwrap()).unwrap();
        std::fs::write(&libexec, b"").unwrap();
        assert_eq!(resolve_braille_helper_from(None, Some(&exe)), Some(libexec));
        assert_eq!(resolve_braille_helper_from(None, None), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_sink_forwards_keys_routes_link_notice_and_reports_full() {
        let (itx, mut irx) = mpsc::channel::<BrailleInput>(4);
        let (rtx, mut rrx) = mpsc::channel::<BrailleMsg>(4);
        let sink = DaemonBrailleSink {
            input: itx,
            reader: rtx,
        };
        assert!(sink.key(BrailleKey::Refresh, Some(Arc::from("vr"))));
        assert!(sink.route(
            PresentId(3),
            CellRoute::Caret {
                node: NodeKey {
                    app: AppId {
                        connector: ConnectorId(1),
                        serial: 1,
                    },
                    local: LocalId(9),
                },
                offset: 4,
            }
        ));
        match irx.try_recv().unwrap() {
            BrailleInput::Key { key, driver, .. } => {
                assert_eq!(key, BrailleKey::Refresh);
                assert_eq!(driver.as_deref(), Some("vr"));
            }
            BrailleInput::Route(route) => panic!("expected key: {route:?}"),
        }
        assert!(matches!(
            irx.try_recv().unwrap(),
            BrailleInput::Route(BrailleRouteEvent { present, .. }) if present == PresentId(3)
        ));
        assert!(sink.link(BrailleLink::Waiting));
        assert!(sink.notice(BrailleNotice::DisplayLost));
        assert!(matches!(
            rrx.try_recv().unwrap(),
            BrailleMsg::State(BrailleLink::Waiting)
        ));
        assert!(matches!(
            rrx.try_recv().unwrap(),
            BrailleMsg::Notice(BrailleNotice::DisplayLost)
        ));

        let (itx, _irx) = mpsc::channel::<BrailleInput>(1);
        let (rtx, _rrx) = mpsc::channel::<BrailleMsg>(1);
        let full = DaemonBrailleSink {
            input: itx,
            reader: rtx,
        };
        assert!(full.key(BrailleKey::Home, None));
        assert!(!full.key(BrailleKey::Home, None));
        assert!(full.link(BrailleLink::Lost));
        assert!(!full.link(BrailleLink::Lost));
        assert!(!full.notice(BrailleNotice::Unavailable));
    }
}
