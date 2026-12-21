// SPDX-License-Identifier: GPL-3.0-or-later
//! Private-session acceptance for Block 0.5.0 (M19, ADR-0014 section 13.4): N2 dual exposure,
//! AccessKit-only reading, privacy canary sweep in the presentation log, web refusal, socket
//! reconnect/malformed frames, and the disabled-connector baseline.
//!
//! The tests are `#[ignore]` outside the private-session harness (a documented marker in normal
//! `cargo test`, never a silent pass). Inside `tools/private-session.sh --no-display` the wrapper
//! `tests/harness/accesskit/run_n2.sh` runs them with `--ignored`; if `GORCA_PRIVATE_SESSION=1`
//! and `/gorca-h.` bus paths are absent a test prints an explicit `SKIP:` line (the wrapper turns
//! that into a SKIP result JSON and a nonzero exit). Nothing here touches the live session:
//! daemons connect only to the private buses, applications run inside the private XDG dirs, and
//! child processes started here are killed only by their recorded `Child` handle.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods,
    clippy::too_many_lines,
    clippy::items_after_statements
)]

mod accesskit_support;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use gorca_daemon::{DaemonProbe, Options, SpeechMode, StateLayout, run_with_probe};
use gorca_model::ConnectorKind;
use gorca_rt::CancellationToken;
use gorca_testkit::MockSpeechServer;
use gorca_testkit::accesskit::{
    self, CANARY_PASSWORD, CANARY_PASSWORD_LABEL, CANARY_SENSITIVE_LABEL, CANARY_WEB_APP,
    MalformedFrames, SocketProducer,
};
use serde_json::{Value, json};

fn in_private_session(test: &str) -> bool {
    let ok = std::env::var("GORCA_PRIVATE_SESSION").ok().as_deref() == Some("1")
        && std::env::var("AT_SPI_BUS_ADDRESS").is_ok_and(|s| s.contains("/gorca-h."))
        && std::env::var("DBUS_SESSION_BUS_ADDRESS").is_ok_and(|s| s.contains("/gorca-h."));
    if !ok {
        eprintln!(
            "SKIP: accesskit_n2::{test}: GORCA_PRIVATE_SESSION=1 and /gorca-h. bus paths are required; run tests/harness/accesskit/run_n2.sh"
        );
    }
    ok
}

/// Optional persistent evidence directory set by `run_n2.sh`; presentation logs written here
/// are kept as run artifacts (never deleted). Without it logs stay in the private temp dir.
fn evidence_path(name: &str) -> Option<PathBuf> {
    let dir = std::env::var_os("GORCA_AK_EVIDENCE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join(name))
}

fn parse_present_records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn nonce() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(tag: &str) -> TestDir {
        let path = std::env::temp_dir().join(format!(
            "ak-{tag}-{}-{}",
            std::process::id(),
            nonce() % 100_000
        ));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)
            .unwrap();
        for sub in ["run", "state", "config", "cache", "v"] {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path.join(sub))
                .unwrap();
        }
        TestDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn socket(&self) -> PathBuf {
        self.path.join("run").join("accesskit.sock")
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

async fn wait_until(timeout: Duration, what: &str, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < timeout, "timeout waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

struct Daemon {
    token: CancellationToken,
    join: tokio::task::JoinHandle<Result<(), String>>,
    probe: DaemonProbe,
    socket: PathBuf,
    accesskit: bool,
}

impl Daemon {
    async fn start(
        dir: &TestDir,
        prefer: Option<&str>,
        accesskit: bool,
        present_log: Option<PathBuf>,
        voicego_socket: &Path,
    ) -> Daemon {
        Self::start_with_safe_mode(dir, prefer, accesskit, present_log, voicego_socket, false).await
    }

    async fn start_with_safe_mode(
        dir: &TestDir,
        prefer: Option<&str>,
        accesskit: bool,
        present_log: Option<PathBuf>,
        voicego_socket: &Path,
        safe_mode: bool,
    ) -> Daemon {
        let socket = dir.socket();
        let config = dir.path().join("gorca.toml");
        let mut text = String::from("schema = 9\n");
        if accesskit {
            let _ = std::fmt::Write::write_fmt(
                &mut text,
                format_args!(
                    "[sources]\naccesskit = true\naccesskit_socket = \"{}\"\nprefer = \"{}\"\n",
                    socket.display(),
                    prefer.unwrap_or("atspi"),
                ),
            );
        }
        std::fs::write(&config, text).unwrap();
        let a11y = std::env::var("AT_SPI_BUS_ADDRESS").unwrap();
        let session = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
        let opts = Options {
            speech: SpeechMode::Voicego,
            no_keyboard: true,
            no_pointer: true,
            no_probe: true,
            state_dir: Some(dir.path().join("state")),
            home: Some(dir.path().to_path_buf()),
            config_path: Some(config),
            runtime_dir: Some(dir.path().join("run")),
            present_log,
            safe_mode,
            layout: StateLayout {
                state_dir: Some(dir.path().join("state")),
                config_dir: Some(dir.path().join("config")),
                cache_dir: Some(dir.path().join("cache")),
            },
            ..Options::isolated(
                &a11y,
                &session,
                voicego_socket,
                &dir.path().join("no-ssip.sock"),
            )
        };
        let (probe_tx, probe_rx) = std::sync::mpsc::channel::<DaemonProbe>();
        let token = CancellationToken::new();
        let join_token = token.clone();
        let join = tokio::spawn(async move {
            run_with_probe(opts, join_token, move |probe| {
                let _ = probe_tx.send(probe);
            })
            .await
            .map_err(|e| e.to_string())
        });
        let probe = tokio::task::spawn_blocking(move || {
            probe_rx
                .recv_timeout(Duration::from_secs(15))
                .expect("daemon on_ready probe")
        })
        .await
        .unwrap();
        if accesskit && !safe_mode {
            wait_until(Duration::from_secs(10), "AccessKit socket", || {
                socket.exists()
            })
            .await;
        }
        Daemon {
            token,
            join,
            probe,
            socket,
            accesskit,
        }
    }

    fn socket(&self) -> &Path {
        &self.socket
    }

    async fn stop(self) {
        self.token.cancel();
        let res = tokio::time::timeout(Duration::from_secs(10), self.join)
            .await
            .expect("daemon stopped within deadline");
        assert!(matches!(res, Ok(Ok(()))), "daemon returned {res:?}");
        if self.accesskit {
            assert!(
                !self.socket.exists(),
                "the AccessKit socket is unlinked on shutdown"
            );
        }
    }
}

struct DualApp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    pending: Vec<Value>,
    next_id: u64,
}

impl DualApp {
    fn start(_dir: &TestDir, args: &[&str]) -> DualApp {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/harness/accesskit/dual_app.py");
        let mut cmd = Command::new("/usr/bin/python3");
        cmd.arg(&script).args(args);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .env("PYTHONUNBUFFERED", "1");
        let mut child = cmd.spawn().expect("spawn dual_app.py");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("dual_app stdout");
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        DualApp {
            child,
            stdin,
            lines,
            pending: Vec::new(),
            next_id: 1,
        }
    }

    fn next_value(&mut self, timeout: Duration) -> Result<Value, String> {
        match self.lines.recv_timeout(timeout) {
            Ok(line) => {
                serde_json::from_str(&line).map_err(|e| format!("dual_app line {line:?}: {e}"))
            }
            Err(RecvTimeoutError::Timeout) => Err("dual_app line timeout".to_owned()),
            Err(RecvTimeoutError::Disconnected) => Err(format!(
                "dual_app exited early (status {:?})",
                self.child.try_wait()
            )),
        }
    }

    fn wait_event(&mut self, name: &str, timeout: Duration) -> Value {
        let start = Instant::now();
        if let Some(pos) = self.pending.iter().position(|v| v["event"] == name) {
            return self.pending.remove(pos);
        }
        loop {
            let left = timeout
                .checked_sub(start.elapsed())
                .unwrap_or(Duration::ZERO);
            let v = self.next_value(left).unwrap_or_else(|e| {
                panic!("waiting for event {name}: {e}; pending={:?}", self.pending)
            });
            if v["event"] == name {
                return v;
            }
            assert!(
                v["event"] != "error",
                "dual_app error while waiting for {name}: {v}"
            );
            self.pending.push(v);
        }
    }

    fn cmd(&mut self, mut body: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        body["id"] = json!(id);
        let line = format!("{body}\n");
        self.stdin
            .as_mut()
            .expect("stdin")
            .write_all(line.as_bytes())
            .unwrap();
        self.stdin.as_mut().unwrap().flush().unwrap();
        let start = Instant::now();
        loop {
            if let Some(pos) = self
                .pending
                .iter()
                .position(|v| v["event"] == "reply" && v["id"] == json!(id))
            {
                let v = self.pending.remove(pos);
                assert_eq!(v["ok"], true, "dual_app command failed: {v}");
                return v;
            }
            let left = Duration::from_secs(10)
                .checked_sub(start.elapsed())
                .unwrap_or(Duration::ZERO);
            let v = self
                .next_value(left)
                .unwrap_or_else(|e| panic!("dual_app reply for {body}: {e}"));
            if v["event"] == "reply" && v["id"] == json!(id) {
                assert_eq!(v["ok"], true, "dual_app command failed: {v}");
                return v;
            }
            self.pending.push(v);
        }
    }

    fn stop(&mut self) {
        let _ = self.cmd(json!({"cmd": "quit"}));
        drop(self.stdin.take());
        let start = Instant::now();
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(None) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return;
                }
            }
        }
    }
}

impl Drop for DualApp {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let start = Instant::now();
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(None) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return;
                }
            }
        }
    }
}

async fn wait_probe_kind(
    probe: &DaemonProbe,
    want: ConnectorKind,
    expect_count: usize,
    timeout: Duration,
) {
    let start = Instant::now();
    loop {
        let ids = probe.app_ids();
        if ids.len() == expect_count && ids.iter().all(|&a| probe.connector_kind(a) == Some(want)) {
            return;
        }
        assert!(
            start.elapsed() < timeout,
            "probe never reached {expect_count} app(s) of {want:?}: ids={ids:?}, kinds={:?}",
            ids.iter()
                .map(|&a| probe.connector_kind(a))
                .collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Focus a node on the dual app until the speech lane has produced an utterance (the drain may
/// not be ready yet when the first events leave).
async fn prime(app: &mut DualApp, server: &MockSpeechServer) {
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut flip = false;
    loop {
        flip = !flip;
        let node = if flip { "Submit" } else { "Cancel" };
        app.cmd(json!({"cmd": "focus", "node": node}));
        let target = server.spoken().len() + 1;
        if server.wait_spoken(target, Duration::from_millis(300)).await {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the daemon never became ready for the fake app"
        );
    }
    // Leave a known focus (Subscribe, a check box) so the first move of a caller's cycle
    // always changes focus.
    let target = server.spoken().len() + 1;
    app.cmd(json!({"cmd": "focus", "node": "Subscribe"}));
    assert!(
        server.wait_spoken(target, Duration::from_secs(10)).await,
        "prime: Subscribe did not produce an utterance"
    );
    // Let any duplicate/near-simultaneous event settle before counting moves.
    tokio::time::sleep(Duration::from_millis(400)).await;
}

async fn run_n2_combo(prefer: &str, order: &str) {
    let dir = TestDir::new(&format!("n2-{prefer}-{order}"));
    let vdir = dir.path().join("v");
    let mut voicego = MockSpeechServer::start_voicego(&vdir).await.unwrap();
    let log_path = evidence_path(&format!("present-n2-{prefer}-{order}.jsonl"))
        .unwrap_or_else(|| dir.path().join("present.jsonl"));
    let daemon = Daemon::start(
        &dir,
        Some(prefer),
        true,
        Some(log_path.clone()),
        voicego.socket_path(),
    )
    .await;
    let socket = daemon.socket().to_string_lossy().into_owned();
    let mut app = DualApp::start(
        &dir,
        &[
            "--socket",
            &socket,
            "--mode",
            "dual",
            "--order",
            order,
            "--scenario",
            "form",
            "--name",
            "DualDemo",
        ],
    );
    let ready = app.wait_event("ready", Duration::from_secs(15));
    assert_eq!(ready["order"], order);
    let initial = if order == "atspi" {
        ConnectorKind::Atspi
    } else {
        ConnectorKind::AccessKit
    };
    wait_probe_kind(&daemon.probe, initial, 1, Duration::from_secs(15)).await;

    if order == "atspi" {
        app.cmd(json!({"cmd": "connect_ak"}));
    } else {
        app.cmd(json!({"cmd": "register_atspi"}));
        let ev = app.wait_event("atspi_registered", Duration::from_secs(15));
        assert_eq!(ev["ok"], true, "AT-SPI registration failed: {ev}");
    }
    let final_owner = if prefer == "atspi" {
        ConnectorKind::Atspi
    } else {
        ConnectorKind::AccessKit
    };
    wait_probe_kind(&daemon.probe, final_owner, 1, Duration::from_secs(15)).await;
    // Let any preemption/retry settle; there must still be exactly one app actor.
    tokio::time::sleep(Duration::from_millis(350)).await;
    let ids = daemon.probe.app_ids();
    assert_eq!(
        ids.len(),
        1,
        "dual-exposed app must have one actor: {ids:?}"
    );
    assert_eq!(daemon.probe.connector_kind(ids[0]), Some(final_owner));

    prime(&mut app, &voicego).await;
    let mark = voicego.spoken().len();
    let cycle = ["Submit", "Cancel", "Subscribe"];
    let mut duplicates = 0usize;
    for i in 0..20 {
        let node = cycle[i % 3];
        let before = voicego.spoken().len();
        app.cmd(json!({"cmd": "focus", "node": node}));
        let target = before + 1;
        assert!(
            voicego.wait_spoken(target, Duration::from_secs(5)).await,
            "no utterance after focus move {i} ({node})"
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
        let spoken = voicego.spoken();
        if spoken.len() != before + 1 {
            duplicates += spoken.len().saturating_sub(before + 1);
        }
        assert_eq!(
            spoken.len(),
            before + 1,
            "focus move {i} ({node}) must speak once: {:?}",
            &spoken[before.min(spoken.len())..]
        );
        let expected = match node {
            "Submit" => "Submit, button",
            "Cancel" => "Cancel, button",
            "Subscribe" => "Subscribe, check box, not checked",
            _ => unreachable!("cycle node"),
        };
        assert_eq!(
            spoken[before], expected,
            "unexpected utterance for {node} (owner {final_owner:?})"
        );
    }
    let spoken_total = voicego.spoken().len() - mark;
    assert_eq!(spoken_total, 20);
    assert_eq!(duplicates, 0);
    let ids = daemon.probe.app_ids();
    assert_eq!(ids.len(), 1);
    assert_eq!(daemon.probe.connector_kind(ids[0]), Some(final_owner));
    eprintln!(
        "M19-2 N2 prefer={prefer} order={order} pid={} apps=1 moves=20 utterances={spoken_total} duplicates=0 owner={final_owner:?}",
        ready["pid"]
    );

    app.stop();
    wait_until(Duration::from_secs(10), "app gone after quit", || {
        daemon.probe.app_ids().is_empty()
    })
    .await;
    daemon.stop().await;
    let records = parse_present_records(&log_path);
    assert!(
        records.len() >= 20,
        "{prefer}/{order}: presentation log must retain at least 20 move records: {}",
        log_path.display()
    );
    for node in ["Submit", "Cancel", "Subscribe"] {
        assert!(
            records.iter().any(|r| r["name"] == node),
            "{prefer}/{order}: presentation log lacks {node}: {}",
            log_path.display()
        );
    }
    eprintln!(
        "M19-2 N2 presentation_log={} records={}",
        log_path.display(),
        records.len()
    );
    voicego.stop().await;
}

#[ignore = "requires tools/private-session.sh; run tests/harness/accesskit/run_n2.sh"]
#[test]
fn n2_dual_exposure_all_preferences_and_orders() {
    if !in_private_session("n2_dual_exposure_all_preferences_and_orders") {
        return;
    }
    gorca_testkit::harness::run_bounded(4, Duration::from_secs(240), async {
        for prefer in ["atspi", "accesskit"] {
            for order in ["atspi", "accesskit"] {
                run_n2_combo(prefer, order).await;
            }
        }
    });
}

#[ignore = "requires tools/private-session.sh; run tests/harness/accesskit/run_n2.sh"]
#[test]
fn accesskit_only_app_is_read_normally() {
    if !in_private_session("accesskit_only_app_is_read_normally") {
        return;
    }
    gorca_testkit::harness::run_bounded(4, Duration::from_secs(120), async {
        let dir = TestDir::new("akonly");
        let vdir = dir.path().join("v");
        let mut voicego = MockSpeechServer::start_voicego(&vdir).await.unwrap();
        let daemon = Daemon::start(&dir, Some("atspi"), true, None, voicego.socket_path()).await;
        let socket = daemon.socket().to_string_lossy().into_owned();
        let mut app = DualApp::start(
            &dir,
            &[
                "--socket",
                &socket,
                "--mode",
                "accesskit-only",
                "--order",
                "accesskit",
                "--scenario",
                "form",
                "--name",
                "AkOnlyDemo",
            ],
        );
        app.wait_event("ready", Duration::from_secs(10));
        wait_probe_kind(
            &daemon.probe,
            ConnectorKind::AccessKit,
            1,
            Duration::from_secs(10),
        )
        .await;
        prime(&mut app, &voicego).await;
        let mark = voicego.spoken().len();
        for node in ["Submit", "Cancel", "Subscribe", "Submit"] {
            let before = voicego.spoken().len();
            app.cmd(json!({"cmd": "focus", "node": node}));
            assert!(
                voicego
                    .wait_spoken(before + 1, Duration::from_secs(5))
                    .await,
                "no utterance for {node}"
            );
            tokio::time::sleep(Duration::from_millis(80)).await;
            let texts = voicego.spoken();
            assert_eq!(texts.len(), before + 1, "{:?}", &texts[before..]);
            let expected = match node {
                "Submit" => "Submit, button",
                "Cancel" => "Cancel, button",
                "Subscribe" => "Subscribe, check box, not checked",
                _ => unreachable!("cycle node"),
            };
            assert_eq!(texts[before], expected, "unexpected utterance for {node}");
        }
        assert_eq!(voicego.spoken().len() - mark, 4);
        eprintln!(
            "AccessKit-only app: 4/4 focus utterances, owner=AccessKit, button speech={:?}, check speech={:?} (AT-SPI parity)",
            voicego.spoken().get(mark).cloned().unwrap_or_default(),
            voicego.spoken().get(mark + 2).cloned().unwrap_or_default(),
        );
        app.stop();
        wait_until(Duration::from_secs(10), "app gone", || {
            daemon.probe.app_ids().is_empty()
        })
        .await;
        daemon.stop().await;
        voicego.stop().await;
    });
}

#[ignore = "requires tools/private-session.sh; run tests/harness/accesskit/run_n2.sh"]
#[test]
fn disabled_connector_creates_no_socket_and_atspi_baseline_is_unchanged() {
    if !in_private_session("disabled_connector_creates_no_socket_and_atspi_baseline_is_unchanged") {
        return;
    }
    gorca_testkit::harness::run_bounded(4, Duration::from_secs(120), async {
        let dir = TestDir::new("ak-off");
        let vdir = dir.path().join("v");
        let mut voicego = MockSpeechServer::start_voicego(&vdir).await.unwrap();
        let daemon = Daemon::start(&dir, None, false, None, voicego.socket_path()).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let default_socket = dir.path().join("run").join("gorca").join("accesskit.sock");
        assert!(
            !default_socket.exists(),
            "sources.accesskit = false must create no socket (found {})",
            default_socket.display()
        );
        let socket_arg = dir.socket().to_string_lossy().into_owned();
        let mut app = DualApp::start(
            &dir,
            &[
                "--socket",
                &socket_arg,
                "--mode",
                "atspi-only",
                "--scenario",
                "form",
                "--name",
                "AtspiOnly",
            ],
        );
        app.wait_event("ready", Duration::from_secs(10));
        wait_probe_kind(
            &daemon.probe,
            ConnectorKind::Atspi,
            1,
            Duration::from_secs(10),
        )
        .await;
        prime(&mut app, &voicego).await;
        let before = voicego.spoken().len();
        app.cmd(json!({"cmd": "focus", "node": "Submit"}));
        assert!(
            voicego
                .wait_spoken(before + 1, Duration::from_secs(5))
                .await,
            "AT-SPI only baseline did not speak"
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
        let texts = voicego.spoken();
        assert_eq!(texts.len(), before + 1);
        assert_eq!(texts[before], "Submit, button");
        eprintln!("accesskit=false: no socket created; AT-SPI-only baseline unchanged");
        app.stop();
        daemon.stop().await;
        voicego.stop().await;
    });
}

#[ignore = "requires tools/private-session.sh; run tests/harness/accesskit/run_n2.sh"]
#[test]
fn safe_mode_starts_no_accesskit_listener() {
    if !in_private_session("safe_mode_starts_no_accesskit_listener") {
        return;
    }
    gorca_testkit::harness::run_bounded(4, Duration::from_secs(120), async {
        let dir = TestDir::new("ak-safe");
        let vdir = dir.path().join("v");
        let mut voicego = MockSpeechServer::start_voicego(&vdir).await.unwrap();
        // Config asks for AccessKit, but --safe-mode must start no listener and create no socket.
        let daemon = Daemon::start_with_safe_mode(
            &dir,
            Some("atspi"),
            true,
            None,
            voicego.socket_path(),
            true,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(
            !daemon.socket().exists(),
            "safe mode must create no configured AccessKit socket (found {})",
            daemon.socket().display()
        );
        let default_socket = dir.path().join("run").join("gorca").join("accesskit.sock");
        assert!(
            !default_socket.exists(),
            "safe mode must create no default AccessKit socket (found {})",
            default_socket.display()
        );
        eprintln!("safe_mode=true with sources.accesskit=true: no socket created");
        daemon.stop().await;
        voicego.stop().await;
    });
}

#[ignore = "requires tools/private-session.sh; run tests/harness/accesskit/run_n2.sh"]
#[test]
fn privacy_canary_sweep_and_web_refusal_in_private_session() {
    if !in_private_session("privacy_canary_sweep_and_web_refusal_in_private_session") {
        return;
    }
    gorca_testkit::harness::run_bounded(4, Duration::from_secs(180), async {
        let tag = nonce();
        // X-1 / X-6 password dialog and X-5 sensitive app: the presentation log redacts the
        // canaries; PR-0 speech itself is not filtered.
        for (scenario, name, label, value) in [
            (
                "password",
                "Login",
                format!("{CANARY_PASSWORD_LABEL}-{tag}"),
                format!("{CANARY_PASSWORD}-{tag}"),
            ),
            (
                "sensitive",
                "seahorse",
                format!("{CANARY_SENSITIVE_LABEL}-{tag}"),
                String::new(),
            ),
        ] {
            let dir = TestDir::new(&format!("priv-{scenario}"));
            let vdir = dir.path().join("v");
            let mut voicego = MockSpeechServer::start_voicego(&vdir).await.unwrap();
            let log_path = evidence_path(&format!("present-privacy-{scenario}.jsonl"))
                .unwrap_or_else(|| dir.path().join("present.jsonl"));
            let daemon = Daemon::start(
                &dir,
                Some("atspi"),
                true,
                Some(log_path.clone()),
                voicego.socket_path(),
            )
            .await;
            let socket = daemon.socket().to_string_lossy().into_owned();
            let mut args = vec![
                "--socket".to_owned(),
                socket.clone(),
                "--mode".to_owned(),
                "accesskit-only".to_owned(),
                "--order".to_owned(),
                "accesskit".to_owned(),
                "--scenario".to_owned(),
                scenario.to_owned(),
                "--name".to_owned(),
                name.to_owned(),
                "--canary-label".to_owned(),
                label.clone(),
            ];
            if !value.is_empty() {
                args.push("--canary-value".to_owned());
                args.push(value.clone());
            }
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let mut app = DualApp::start(&dir, &arg_refs);
            app.wait_event("ready", Duration::from_secs(10));
            wait_probe_kind(
                &daemon.probe,
                ConnectorKind::AccessKit,
                1,
                Duration::from_secs(10),
            )
            .await;
            let target = voicego.spoken().len() + 1;
            app.cmd(json!({"cmd": "focus", "node": 2}));
            assert!(
                voicego.wait_spoken(target, Duration::from_secs(10)).await,
                "{scenario}: no presentation for the focused node"
            );
            // Let the presentation log writer flush its record.
            wait_until(Duration::from_secs(5), "presentation log written", || {
                log_path.exists() && std::fs::metadata(&log_path).is_ok_and(|m| m.len() > 64)
            })
            .await;
            app.stop();
            daemon.stop().await;
            let raw = std::fs::read_to_string(&log_path).unwrap_or_default();
            assert!(
                raw.contains("redacted"),
                "{scenario}: present log lacks redaction: {raw}"
            );
            assert!(
                !raw.contains(&label),
                "{scenario}: canary label reached the presentation log"
            );
            if !value.is_empty() {
                assert!(
                    !raw.contains(&value),
                    "{scenario}: canary value reached the presentation log"
                );
            }
            eprintln!(
                "privacy {scenario}: presented, canary absent from presentation log={} lines={} redacted",
                log_path.display(),
                raw.lines().count().saturating_sub(1)
            );
            voicego.stop().await;
        }

        // X-10: a gecko-claiming AccessKit app is refused (no app actor, canary never logged).
        let dir = TestDir::new("webrefuse");
        let vdir = dir.path().join("v");
        let mut voicego = MockSpeechServer::start_voicego(&vdir).await.unwrap();
        let daemon = Daemon::start(&dir, Some("atspi"), true, None, voicego.socket_path()).await;
        let socket = daemon.socket().to_string_lossy().into_owned();
        let web_canary = format!("{CANARY_WEB_APP}-{tag}");
        let mut app = DualApp::start(
            &dir,
            &[
                "--socket",
                &socket,
                "--mode",
                "accesskit-only",
                "--order",
                "accesskit",
                "--scenario",
                "web",
                "--name",
                &web_canary,
                "--toolkit",
                "gecko",
            ],
        );
        app.wait_event("ready", Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(
            daemon.probe.app_ids().is_empty(),
            "gecko AccessKit app must be refused: {:?}",
            daemon.probe.app_ids()
        );
        assert!(voicego.spoken().is_empty());
        eprintln!("privacy web_refused: gecko AccessKit app refused, 0 app actors");
        app.stop();
        daemon.stop().await;
        voicego.stop().await;
    });
}

#[ignore = "requires tools/private-session.sh; run tests/harness/accesskit/run_n2.sh"]
#[test]
fn socket_reconnect_disconnect_and_malformed_frames_in_daemon() {
    if !in_private_session("socket_reconnect_disconnect_and_malformed_frames_in_daemon") {
        return;
    }
    gorca_testkit::harness::run_bounded(4, Duration::from_secs(120), async {
        let dir = TestDir::new("sock");
        let vdir = dir.path().join("v");
        let mut voicego = MockSpeechServer::start_voicego(&vdir).await.unwrap();
        let daemon = Daemon::start(&dir, Some("atspi"), true, None, voicego.socket_path()).await;
        let socket = daemon.socket().to_path_buf();

        let mut p1 = SocketProducer::connect_retry(&socket, Duration::from_secs(5))
            .await
            .unwrap();
        p1.send_hello(Some("SockDemo"), Some("gtk4")).await.unwrap();
        p1.send_update(&accesskit::form_update(Some(8)))
            .await
            .unwrap();
        wait_probe_kind(
            &daemon.probe,
            ConnectorKind::AccessKit,
            1,
            Duration::from_secs(10),
        )
        .await;
        let app1 = daemon.probe.app_ids()[0];

        // A malformed session on a second connection is closed without affecting app1.
        let mut bad = SocketProducer::connect_retry(&socket, Duration::from_secs(5))
            .await
            .unwrap();
        bad.send_raw(&MalformedFrames::bad_magic()).await.unwrap();
        assert!(
            bad.closed_within(Duration::from_secs(2)).await,
            "malformed session was not closed"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(daemon.probe.app_ids(), vec![app1]);

        // Disconnect retires the app; reconnect creates a new AppId (serials never reused).
        drop(p1);
        wait_until(Duration::from_secs(10), "app1 gone after EOF", || {
            daemon.probe.app_ids().is_empty()
        })
        .await;
        let mut p2 = SocketProducer::connect_retry(&socket, Duration::from_secs(5))
            .await
            .unwrap();
        p2.send_hello(Some("SockDemo"), Some("gtk4")).await.unwrap();
        p2.send_update(&accesskit::form_update(Some(9)))
            .await
            .unwrap();
        wait_probe_kind(
            &daemon.probe,
            ConnectorKind::AccessKit,
            1,
            Duration::from_secs(10),
        )
        .await;
        let app2 = daemon.probe.app_ids()[0];
        assert_ne!(app2, app1);
        assert_eq!(app2.connector, app1.connector);
        p2.send_close(Some("done")).await.unwrap();
        wait_until(Duration::from_secs(10), "app2 gone after Close", || {
            daemon.probe.app_ids().is_empty()
        })
        .await;
        eprintln!(
            "socket: reconnect new AppId serial {} -> {}, malformed session isolated, unlink on shutdown",
            app1.serial, app2.serial
        );
        daemon.stop().await;
        voicego.stop().await;
    });
}
