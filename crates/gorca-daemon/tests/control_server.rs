// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests of the `org.gorca.Control1` D-Bus server (M14 S-2).
//!
//! Every test starts its own private `dbus-daemon` with a unique configuration under
//! `CARGO_TARGET_TMPDIR` and kills only that child on drop. No live session bus, a11y bus or
//! desktop process is touched.
#![allow(
    clippy::pedantic,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::similar_names
)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use gorca_config::control::{self as ctl, ControlTarget};
use gorca_config::profiles::{
    BaseLayers, ExtKeyMeta, ExtSchema, ExtState, ExtType, ProfileCell, ProfileSet, ProfileSnapshot,
    UserBase, parse_user_profile, product_rows,
};
use gorca_config::{Presets, Settings, Value, load};
use gorca_core::{ControlMsg, ControlOp, ControlReply};
use gorca_daemon::control::auth::RawCredentials;
use gorca_daemon::control::limits::BucketSpec;
use gorca_daemon::control::{
    CONTROL1_NAME, CONTROL1_PATH, ChangedKinds, ChangedNotifier, ControlConfig, ControlError,
    ControlReadView, CredentialSource, DictInfoWire, Limits, StartOutcome, TriggerWire, VERSION,
    start,
};
use gorca_dbus::DbusError;
use gorca_dbus::call_method;
use gorca_rt::{BoxFuture, CancellationToken, Deadline, mpsc};
use zbus::zvariant::{DynamicType, OwnedValue, Value as ZValue};
use zbus::{Connection, Message};

const ROOT: &str = "org.gorca.Control1";
const SETTINGS: &str = "org.gorca.Control1.Settings";
const PROFILES: &str = "org.gorca.Control1.Profiles";
const DICTIONARIES: &str = "org.gorca.Control1.Dictionaries";
const SPEECH: &str = "org.gorca.Control1.Speech";
const COMMANDS: &str = "org.gorca.Control1.Commands";
const EXTENSIONS: &str = "org.gorca.Control1.Extensions";

const GLOBAL: &str = "schema = 5\n[speech]\nrate = 70\nvoice = \"curr\"\nlanguage = \"en\"\nvoices = [\"ru=milena\", \"en=alice\"]\n[browse]\nenabled = false\n[extensions]\ndisabled = [\"ext-foo\"]\n";

/// Minimal fake ShellHelper for the settings-launch tests: records `ActivateApp` calls and
/// answers a successful raise.
#[derive(Clone)]
struct FakeSettingsHelper {
    calls: Arc<Mutex<Vec<(String, String)>>>,
}

#[zbus::interface(name = "org.gorca.ShellHelper")]
impl FakeSettingsHelper {
    async fn activate_app(&self, desktop_id: String, page: String) -> HashMap<String, OwnedValue> {
        self.calls.lock().unwrap().push((desktop_id, page));
        let val = |v: ZValue<'_>| OwnedValue::try_from(v).unwrap();
        HashMap::from([
            ("action".to_owned(), val(ZValue::from("raised"))),
            ("page".to_owned(), val(ZValue::from("sent"))),
            ("window".to_owned(), val(ZValue::from(42_u64))),
        ])
    }
}

/// One private bus daemon owned by one test.
struct PrivateBus {
    child: Child,
    _dir: tempfile::TempDir,
    address: String,
}

impl PrivateBus {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket_dir = dir.path().join("bus");
        std::fs::create_dir_all(&socket_dir).unwrap();
        let conf = format!(
            "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\"\n \
             \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
             <busconfig>\n  <type>session</type>\n  <listen>unix:dir={}</listen>\n  \
             <auth>EXTERNAL</auth>\n  <policy context=\"default\">\n    \
             <allow send_destination=\"*\"/>\n    <allow own=\"*\"/>\n    \
             <allow receive_sender=\"*\"/>\n  </policy>\n</busconfig>\n",
            socket_dir.display()
        );
        let conf_path = dir.path().join("bus.conf");
        std::fs::write(&conf_path, conf).unwrap();
        let mut child = Command::new("dbus-daemon")
            .arg("--config-file")
            .arg(&conf_path)
            .args(["--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("dbus-daemon must be installed for Control1 integration tests");
        let stdout = child.stdout.take().unwrap();
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let address = line.trim().to_owned();
        assert!(
            address.starts_with("unix:"),
            "dbus-daemon address: {address:?}"
        );
        Self {
            child,
            _dir: dir,
            address,
        }
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        // Only the child process this test spawned is killed.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn connect(bus: &PrivateBus) -> Connection {
    zbus::connection::Builder::address(bus.address.as_str())
        .unwrap()
        .build()
        .await
        .unwrap()
}

fn dl() -> Deadline {
    Deadline(Instant::now() + Duration::from_secs(10))
}

async fn call_raw<B: serde::Serialize + DynamicType>(
    conn: &Connection,
    iface: &str,
    member: &str,
    body: &B,
) -> Result<Message, DbusError> {
    call_method(
        conn,
        dl(),
        CONTROL1_NAME,
        CONTROL1_PATH,
        iface,
        member,
        body,
    )
    .await
}

async fn call0(conn: &Connection, iface: &str, member: &str) -> Result<Message, DbusError> {
    call_raw(conn, iface, member, &()).await
}

fn err_name(e: &DbusError) -> String {
    match e {
        DbusError::Zbus(zbus::Error::MethodError(name, _, _)) => name.to_string(),
        DbusError::Zbus(other) => format!("zbus:{other}"),
        DbusError::Timeout => "client-timeout".to_owned(),
    }
}

fn expect_error(r: Result<Message, DbusError>, suffix: &str) {
    match r {
        Ok(_) => panic!("expected org.gorca.Control1.Error.{suffix}, got success"),
        Err(e) => assert_eq!(
            err_name(&e),
            format!("org.gorca.Control1.Error.{suffix}"),
            "unexpected error: {e}"
        ),
    }
}

fn expect_unavailable_containing(r: Result<Message, DbusError>, needle: &str) {
    match r {
        Ok(_) => panic!("expected Unavailable containing {needle:?}, got success"),
        Err(DbusError::Zbus(zbus::Error::MethodError(name, msg, _))) => {
            assert_eq!(name.to_string(), "org.gorca.Control1.Error.Unavailable");
            let msg = msg.unwrap_or_default();
            assert!(msg.contains(needle), "unexpected message {msg:?}");
        }
        Err(e) => panic!("expected Unavailable containing {needle:?}, got {e}"),
    }
}

fn ext_schema() -> ExtSchema {
    let mut ext = ExtSchema::new();
    ext.add_meta(
        "ext-foo",
        vec![
            (
                "flag".to_owned(),
                ExtType::Bool,
                ExtKeyMeta {
                    profileable: true,
                    privacy: false,
                    default: Some(Value::Bool(true)),
                    label: Some("Foo flag".to_owned()),
                    help: Some("The foo flag.".to_owned()),
                },
            ),
            (
                "level".to_owned(),
                ExtType::Int { min: 0, max: 10 },
                ExtKeyMeta {
                    profileable: true,
                    privacy: true,
                    default: Some(Value::Int(5)),
                    label: None,
                    help: None,
                },
            ),
        ],
    );
    ext
}

fn snapshot() -> ProfileSnapshot {
    let ext = ext_schema();
    let loaded = load(Some(GLOBAL), &Presets::builtin());
    assert!(loaded.file_ok);
    let mut base = BaseLayers {
        user: UserBase {
            file: loaded.patch,
            ext: Default::default(),
            hash: loaded.hash,
        },
        ext_defaults: ext.defaults(),
        ext_schema: ext.clone(),
        ..BaseLayers::default()
    };
    base.ext_states
        .insert("ext-foo".to_owned(), ExtState::Active);
    let ff = parse_user_profile(
        "firefox",
        "schema = 5\n[profile]\nname = \"Firefox\"\n[[profile.trigger]]\napp = { name = [\"firefox\"] }\n[speech]\nrate = 60\n",
        &ext,
    )
    .profile
    .unwrap();
    let term = parse_user_profile(
        "terminal",
        "schema = 5\n[profile]\nname = \"Terminal\"\ntrigger = [{ context = \"terminal\" }]\n[speech]\nrate = 40\n",
        &ext,
    )
    .profile
    .unwrap();
    let (set, diags) = ProfileSet::build(product_rows(), vec![Arc::new(ff), Arc::new(term)]);
    assert!(diags.is_empty(), "{diags:?}");
    ProfileSnapshot::new(Arc::new(set), Arc::new(base))
}

fn effective_settings(cell: &ProfileCell) -> Settings {
    ctl::effective_without_focus(&cell.load()).settings
}

/// Shared test handles plus a `ControlConfig` wired to them.
struct Rig {
    cell: Arc<ProfileCell>,
    settings: Arc<ArcSwap<Settings>>,
    read_view: Arc<ArcSwap<ControlReadView>>,
    shutdown: CancellationToken,
    restart_requested: Arc<AtomicBool>,
    changed: Arc<ChangedNotifier>,
}

impl Rig {
    fn new() -> Self {
        let cell = Arc::new(ProfileCell::new(snapshot()));
        let settings = Arc::new(ArcSwap::from_pointee(effective_settings(&cell)));
        Self {
            cell,
            settings,
            read_view: Arc::new(ArcSwap::from_pointee(ControlReadView::default())),
            shutdown: CancellationToken::new(),
            restart_requested: Arc::new(AtomicBool::new(false)),
            changed: Arc::new(ChangedNotifier::new()),
        }
    }

    fn config(&self) -> ControlConfig {
        let mut cfg = ControlConfig::new(
            Arc::clone(&self.cell),
            Arc::clone(&self.settings),
            Arc::clone(&self.read_view),
            self.shutdown.clone(),
        );
        cfg.env_language = "en".to_owned();
        cfg.restart_requested = Arc::clone(&self.restart_requested);
        cfg.changed = Arc::clone(&self.changed);
        cfg
    }
}

async fn launch(bus: &PrivateBus, cfg: ControlConfig) -> (Connection, tokio::task::JoinHandle<()>) {
    match start(&bus.address, cfg).await {
        StartOutcome::Running(rt) => {
            let client = connect(bus).await;
            let task = tokio::spawn((*rt).run());
            (client, task)
        }
        other => panic!("control server did not start: {other:?}"),
    }
}

async fn stop(rig: &Rig, task: tokio::task::JoinHandle<()>) {
    rig.shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
}

type LookupFn = dyn Fn(&str, Deadline) -> BoxFuture<'static, Result<RawCredentials, ControlError>>
    + Send
    + Sync;

/// Test credential source: `lookup` answers from an injected closure.
struct TestCreds {
    lookup: Box<LookupFn>,
}

impl TestCreds {
    fn constant(uid: Option<u32>) -> Arc<Self> {
        Arc::new(Self {
            lookup: Box::new(move |_name, _deadline| {
                Box::pin(async move {
                    Ok(RawCredentials {
                        uid,
                        pid: Some(std::process::id()),
                        pidfd: None,
                    })
                })
            }),
        })
    }
}

impl CredentialSource for TestCreds {
    fn lookup(
        &self,
        name: &str,
        deadline: Deadline,
    ) -> BoxFuture<'_, Result<RawCredentials, ControlError>> {
        (self.lookup)(name, deadline)
    }
}

fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

#[tokio::test]
async fn ping_and_system_credentials_work_over_a_private_bus() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    // No injected source: the server uses GetConnectionCredentials on its own bus connection.
    let cfg = rig.config();
    let (client, task) = launch(&bus, cfg).await;
    let msg = call0(&client, ROOT, "Ping").await.unwrap();
    let version: u32 = msg.body().deserialize().unwrap();
    assert_eq!(version, VERSION);
    let v: OwnedValue = call_raw(
        &client,
        "org.freedesktop.DBus.Properties",
        "Get",
        &(ROOT, "Version"),
    )
    .await
    .unwrap()
    .body()
    .deserialize()
    .unwrap();
    assert_eq!(u32::try_from(v).unwrap(), 1);
    stop(&rig, task).await;
}

#[tokio::test]
async fn credentials_are_checked_fail_closed_and_cached_per_unique_name() {
    let bus = PrivateBus::start();
    let good = connect(&bus).await;
    let other = connect(&bus).await;
    let missing = connect(&bus).await;
    let good_name = good.unique_name().unwrap().to_string();
    let other_name = other.unique_name().unwrap().to_string();
    assert_ne!(good_name, other_name);
    let my_uid = uid();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_in = Arc::clone(&calls);
    let creds = Arc::new(TestCreds {
        lookup: Box::new(move |name, _deadline| {
            calls_in.fetch_add(1, Ordering::SeqCst);
            let uid = if name == good_name.as_str() {
                Some(my_uid)
            } else if name == other_name.as_str() {
                Some(my_uid.wrapping_add(1))
            } else {
                None
            };
            Box::pin(async move {
                Ok(RawCredentials {
                    uid,
                    pid: Some(std::process::id()),
                    pidfd: None,
                })
            })
        }),
    });
    let rig = Rig::new();
    let mut cfg = rig.config();
    cfg.credentials = Some(creds);
    let (client, task) = launch(&bus, cfg).await;
    drop(client);
    let ping = call0(&good, ROOT, "Ping").await.unwrap();
    assert_eq!(ping.body().deserialize::<u32>().unwrap(), VERSION);
    // A second call is answered from the cache: no second credential lookup.
    let before = calls.load(Ordering::SeqCst);
    let ping = call0(&good, ROOT, "Ping").await.unwrap();
    assert_eq!(ping.body().deserialize::<u32>().unwrap(), VERSION);
    assert_eq!(calls.load(Ordering::SeqCst), before);

    expect_error(call0(&other, ROOT, "Ping").await, "AccessDenied");
    expect_error(call0(&missing, ROOT, "Ping").await, "AccessDenied");
    // Cached negative decisions also answer immediately.
    let before = calls.load(Ordering::SeqCst);
    expect_error(call0(&other, ROOT, "Ping").await, "AccessDenied");
    assert_eq!(calls.load(Ordering::SeqCst), before);
    stop(&rig, task).await;
}

#[tokio::test]
async fn rate_limit_exhaustion_returns_busy() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let mut cfg = rig.config();
    cfg.limits = Limits {
        all: BucketSpec::new(0.001, 2.0),
        ..Limits::default()
    };
    cfg.credentials = Some(TestCreds::constant(Some(uid())));
    let (client, task) = launch(&bus, cfg).await;
    assert!(call0(&client, ROOT, "Ping").await.is_ok());
    assert!(call0(&client, ROOT, "Ping").await.is_ok());
    expect_error(call0(&client, ROOT, "Ping").await, "Busy");
    stop(&rig, task).await;
}

#[tokio::test]
async fn a_seventeenth_call_in_flight_is_busy_and_permits_are_released() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let arrived = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let arrived_in = Arc::clone(&arrived);
    let calls_in = Arc::clone(&calls);
    let gate_in = Arc::clone(&gate);
    let my_uid = uid();
    let creds = Arc::new(TestCreds {
        lookup: Box::new(move |_name, _deadline| {
            calls_in.fetch_add(1, Ordering::SeqCst);
            let arrived_in = Arc::clone(&arrived_in);
            let gate_in = Arc::clone(&gate_in);
            Box::pin(async move {
                arrived_in.fetch_add(1, Ordering::SeqCst);
                let permit = gate_in.acquire().await.expect("gate is never closed");
                permit.forget();
                Ok(RawCredentials {
                    uid: Some(my_uid),
                    pid: Some(std::process::id()),
                    pidfd: None,
                })
            })
        }),
    });
    let mut cfg = rig.config();
    cfg.credentials = Some(creds);
    let (client, task) = launch(&bus, cfg).await;
    // Diagnostics has a 10 s deadline, so the 16 held lookups cannot expire while we send the
    // 17th call.
    let mut held = Vec::with_capacity(16);
    for _ in 0..16 {
        let c = client.clone();
        held.push(tokio::spawn(
            async move { call0(&c, ROOT, "Diagnostics").await },
        ));
    }
    let wait = Instant::now();
    while arrived.load(Ordering::SeqCst) < 16 {
        assert!(
            wait.elapsed() < Duration::from_secs(3),
            "lookups did not start"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 16);
    expect_error(call0(&client, ROOT, "Ping").await, "Busy");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        16,
        "the 17th call never reached auth"
    );
    gate.add_permits(16);
    for h in held {
        let msg = h.await.unwrap().unwrap();
        let (path, diags): (String, Vec<(String, String, String, String)>) =
            msg.body().deserialize().unwrap();
        assert!(path.is_empty());
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].0, "io");
    }
    // Permits were released: a fresh call now succeeds.
    let msg = call0(&client, ROOT, "Ping").await.unwrap();
    assert_eq!(msg.body().deserialize::<u32>().unwrap(), VERSION);
    stop(&rig, task).await;
}

#[tokio::test]
async fn a_held_reader_times_out_and_drops_the_reply_sender() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let (tx, mut rx) = mpsc::channel(4);
    let mut cfg = rig.config();
    cfg.credentials = Some(TestCreds::constant(Some(uid())));
    cfg.control = Some(tx);
    let (client, task) = launch(&bus, cfg).await;
    let start = Instant::now();
    let r = call_raw(
        &client,
        SETTINGS,
        "Set",
        &("global", "speech.rate", leaf_int(55)),
    )
    .await;
    expect_error(r, "Timeout");
    assert!(start.elapsed() >= Duration::from_millis(200));
    let msg = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    match msg {
        ControlMsg::Control(req) => {
            assert_eq!(
                req.op,
                ControlOp::Set {
                    target: "global".to_owned(),
                    key: "speech.rate".to_owned(),
                    value: Value::Int(55),
                }
            );
            assert!(
                req.reply.is_closed(),
                "the timed-out future must be dropped"
            );
        }
        other => panic!("unexpected control message: {other:?}"),
    }
    // The in-flight permit was released by the timeout.
    assert!(call0(&client, ROOT, "Ping").await.is_ok());
    stop(&rig, task).await;
}

fn leaf_int(n: i64) -> OwnedValue {
    OwnedValue::from(n)
}

fn leaf_str(s: &str) -> OwnedValue {
    ZValue::from(s).try_to_owned().unwrap()
}

#[tokio::test]
async fn size_and_type_caps_return_invalid() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let mut cfg = rig.config();
    cfg.credentials = Some(TestCreds::constant(Some(uid())));
    let (client, task) = launch(&bus, cfg).await;

    let long_lang = "x".repeat(36);
    expect_error(
        call_raw(&client, SETTINGS, "GetSchema", &(long_lang,)).await,
        "Invalid",
    );
    let long_target = "x".repeat(161);
    expect_error(
        call_raw(&client, SETTINGS, "GetLayer", &(long_target,)).await,
        "Invalid",
    );
    let too_many_keys = vec!["speech.rate".to_owned(); 1025];
    let empty_ctx: HashMap<String, OwnedValue> = HashMap::new();
    expect_error(
        call_raw(
            &client,
            SETTINGS,
            "GetEffective",
            &(empty_ctx, too_many_keys),
        )
        .await,
        "Invalid",
    );
    let long_key = "x".repeat(129);
    let keys = vec![long_key];
    let empty_ctx: HashMap<String, OwnedValue> = HashMap::new();
    expect_error(
        call_raw(&client, SETTINGS, "GetEffective", &(empty_ctx, keys)).await,
        "Invalid",
    );
    expect_error(
        call_raw(
            &client,
            PROFILES,
            "Create",
            &("x".repeat(129), Vec::<TriggerWire>::new()),
        )
        .await,
        "Invalid",
    );
    expect_error(
        call_raw(&client, DICTIONARIES, "Rules", &("default", 0u32, 501u32)).await,
        "Invalid",
    );
    expect_error(
        call_raw(&client, SPEECH, "Voices", &("en", 0u32, 501u32)).await,
        "Invalid",
    );
    let long_voice = "v".repeat(129);
    let long_text = "t".repeat(257);
    expect_error(
        call_raw(&client, SPEECH, "PreviewVoice", &(long_voice, long_text)).await,
        "Invalid",
    );
    // A value of the wrong type is a structured wrong-type diagnostic, not a protocol error.
    let msg = call_raw(
        &client,
        SETTINGS,
        "Set",
        &("global", "speech.rate", leaf_str("loud")),
    )
    .await
    .unwrap();
    let diags: Vec<(String, String, String, String)> = msg.body().deserialize().unwrap();
    assert_eq!(diags[0].0, "wrong-type");
    assert_eq!(diags[0].1, "error");
    assert_eq!(diags[0].2, "speech.rate");
    stop(&rig, task).await;
}

async fn fake_reader(
    mut rx: mpsc::Receiver<ControlMsg>,
    ops: Arc<Mutex<Vec<ControlOp>>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if let ControlMsg::Control(req) = msg {
                ops.lock().unwrap().push(req.op.clone());
                let _ = req.reply.send(ControlReply::Diags(Vec::new())).await;
            }
        }
    })
}

#[tokio::test]
async fn writes_forward_to_the_reader_with_bounded_replies() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let (tx, rx) = mpsc::channel(16);
    let ops = Arc::new(Mutex::new(Vec::new()));
    let reader = fake_reader(rx, Arc::clone(&ops)).await;
    let mut cfg = rig.config();
    cfg.credentials = Some(TestCreds::constant(Some(uid())));
    cfg.control = Some(tx);
    let (client, task) = launch(&bus, cfg).await;

    // Save, Revert and Reload forward to the Reader and relay its diagnostics.
    for member in ["Save", "Revert", "Reload"] {
        let msg = call0(&client, ROOT, member).await.unwrap();
        let diags: Vec<(String, String, String, String)> = msg.body().deserialize().unwrap();
        assert!(diags.is_empty(), "{member} returned {diags:?}");
    }
    // Settings.Set and Reset validate, then forward the rendered target.
    let msg = call_raw(
        &client,
        SETTINGS,
        "Set",
        &("global", "speech.rate", leaf_int(55)),
    )
    .await
    .unwrap();
    let diags: Vec<(String, String, String, String)> = msg.body().deserialize().unwrap();
    assert!(diags.is_empty());
    let msg = call_raw(&client, SETTINGS, "Reset", &("global", "speech.rate"))
        .await
        .unwrap();
    let diags: Vec<(String, String, String, String)> = msg.body().deserialize().unwrap();
    assert!(diags.is_empty());
    // Extensions.SetEnabled rewrites extensions.disabled and warns about the restart.
    let msg = call_raw(&client, EXTENSIONS, "SetEnabled", &("ext-foo", true))
        .await
        .unwrap();
    let diags: Vec<(String, String, String, String)> = msg.body().deserialize().unwrap();
    assert!(
        diags
            .iter()
            .any(|d| d.1 == "warning" && d.2 == "extensions.disabled"),
        "expected restart-required warning, got {diags:?}"
    );

    let seen = ops.lock().unwrap().clone();
    assert!(seen.contains(&ControlOp::Save));
    assert!(seen.contains(&ControlOp::Revert));
    assert!(seen.contains(&ControlOp::Reload));
    assert!(seen.contains(&ControlOp::Set {
        target: "global".to_owned(),
        key: "speech.rate".to_owned(),
        value: Value::Int(55),
    }));
    assert!(seen.contains(&ControlOp::Reset {
        target: "global".to_owned(),
        key: "speech.rate".to_owned(),
    }));
    assert!(seen.contains(&ControlOp::Set {
        target: "global".to_owned(),
        key: "extensions.disabled".to_owned(),
        value: Value::StrList(Vec::new()),
    }));
    // Every one of the six calls was answered: no spurious extra request.
    assert_eq!(seen.len(), 6, "seen ops: {seen:?}");
    reader.abort();
    stop(&rig, task).await;
}

#[tokio::test]
async fn safe_mode_allows_reads_and_l5_edits_but_refuses_content_mutations() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let (tx, rx) = mpsc::channel(16);
    let ops = Arc::new(Mutex::new(Vec::new()));
    let reader = fake_reader(rx, Arc::clone(&ops)).await;
    let mut cfg = rig.config();
    cfg.safe_mode = true;
    cfg.credentials = Some(TestCreds::constant(Some(uid())));
    cfg.control = Some(tx);
    let (client, task) = launch(&bus, cfg).await;

    // Reads work in safe mode.
    assert!(call0(&client, ROOT, "Ping").await.is_ok());
    assert!(
        call_raw(&client, SETTINGS, "GetSchema", &("en",))
            .await
            .is_ok()
    );
    assert!(call0(&client, PROFILES, "List").await.is_ok());
    // Global L5 edits and Save are allowed.
    let msg = call_raw(
        &client,
        SETTINGS,
        "Set",
        &("global", "speech.rate", leaf_int(55)),
    )
    .await
    .unwrap();
    let diags: Vec<(String, String, String, String)> = msg.body().deserialize().unwrap();
    assert!(diags.is_empty());
    let msg = call0(&client, ROOT, "Save").await.unwrap();
    let diags: Vec<(String, String, String, String)> = msg.body().deserialize().unwrap();
    assert!(diags.is_empty());

    // Profile, dictionary, symbol, keymap and extension enablement edits are refused.
    expect_unavailable_containing(
        call_raw(
            &client,
            SETTINGS,
            "Set",
            &("profile:firefox", "speech.rate", leaf_int(55)),
        )
        .await,
        "safe mode",
    );
    expect_unavailable_containing(
        call_raw(
            &client,
            PROFILES,
            "Create",
            &("Safe", Vec::<TriggerWire>::new()),
        )
        .await,
        "safe mode",
    );
    expect_unavailable_containing(
        call_raw(&client, PROFILES, "Rename", &("firefox", "Firefox 2")).await,
        "safe mode",
    );
    expect_unavailable_containing(
        call_raw(&client, PROFILES, "Delete", &("firefox",)).await,
        "safe mode",
    );
    expect_unavailable_containing(
        call_raw(&client, PROFILES, "SetEnabled", &("firefox", false)).await,
        "safe mode",
    );
    expect_unavailable_containing(
        call_raw(&client, PROFILES, "SetPin", &("firefox", "firefox")).await,
        "safe mode",
    );
    expect_unavailable_containing(
        call_raw(
            &client,
            DICTIONARIES,
            "PutRule",
            &("default", HashMap::<String, OwnedValue>::new()),
        )
        .await,
        "safe mode",
    );
    expect_unavailable_containing(
        call_raw(
            &client,
            COMMANDS,
            "Bind",
            &("global", "gorca+ctrl+s", "settings.save"),
        )
        .await,
        "safe mode",
    );
    expect_unavailable_containing(
        call_raw(&client, EXTENSIONS, "SetEnabled", &("ext-foo", false)).await,
        "safe mode",
    );
    // Only the allowed Set and Save reached the Reader.
    let seen = ops.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "safe mode forwarded: {seen:?}");
    reader.abort();
    stop(&rig, task).await;
}

#[tokio::test]
async fn changed_signal_coalesces_kinds_and_properties_changed_tracks_dirty_and_language() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let mut cfg = rig.config();
    cfg.credentials = Some(TestCreds::constant(Some(uid())));
    let (client, task) = launch(&bus, cfg).await;
    // Let the coalescer record the clean initial snapshot.
    tokio::time::sleep(Duration::from_millis(250)).await;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(CONTROL1_NAME)
        .unwrap()
        .path(CONTROL1_PATH)
        .unwrap()
        .build();
    let mut stream = zbus::MessageStream::for_match_rule(rule, &client, Some(64))
        .await
        .unwrap();

    // A delta and a generation bump, plus two notify calls within one 100 ms window.
    let snap = rig.cell.load();
    let dirty = ctl::plan_control_set(
        &snap,
        &ControlTarget::Global,
        &ctl::key_ref(&snap, "speech.rate").unwrap(),
        Value::Int(55),
    )
    .unwrap();
    rig.cell.store(dirty);
    rig.changed.notify(ChangedKinds::DICTIONARIES);
    rig.changed
        .notify(ChangedKinds::SYMBOLS | ChangedKinds::EXTENSIONS);

    let mut changed = Vec::new();
    let mut dirty_prop: Option<bool> = None;
    let deadline = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < deadline && (changed.is_empty() || dirty_prop.is_none()) {
        let left = deadline.saturating_duration_since(Instant::now());
        let msg = match tokio::time::timeout(left, futures_lite::StreamExt::next(&mut stream)).await
        {
            Ok(Some(Ok(m))) => m,
            _ => break,
        };
        let header = msg.header();
        let iface = header
            .interface()
            .map(|i| i.to_string())
            .unwrap_or_default();
        let member = header.member().map(|m| m.to_string()).unwrap_or_default();
        if iface == ROOT && member == "Changed" {
            let kinds: Vec<String> = msg.body().deserialize().unwrap();
            changed.push(kinds);
        } else if iface == "org.freedesktop.DBus.Properties" && member == "PropertiesChanged" {
            let (target, values, _invalid): (String, HashMap<String, OwnedValue>, Vec<String>) =
                msg.body().deserialize().unwrap();
            if target == ROOT
                && let Some(v) = values.get("Dirty")
            {
                dirty_prop = Some(bool::try_from(v.try_clone().unwrap()).unwrap());
            }
        }
    }
    assert_eq!(
        changed,
        vec![vec![
            "settings".to_owned(),
            "profiles".to_owned(),
            "dictionaries".to_owned(),
            "symbols".to_owned(),
            "commands".to_owned(),
            "extensions".to_owned(),
        ]],
        "one coalesced Changed signal"
    );
    assert_eq!(dirty_prop, Some(true), "Dirty property change");
    // No duplicate Changed signal arrives on later ticks.
    let extra = tokio::time::timeout(
        Duration::from_millis(250),
        futures_lite::StreamExt::next(&mut stream),
    )
    .await;
    assert!(extra.is_err(), "unexpected extra signal: {extra:?}");
    let dirty: bool = call_raw(
        &client,
        "org.freedesktop.DBus.Properties",
        "Get",
        &(ROOT, "Dirty"),
    )
    .await
    .unwrap()
    .body()
    .deserialize::<OwnedValue>()
    .map(|v| bool::try_from(v).unwrap())
    .unwrap();
    assert!(dirty);

    // UiLanguage change emits PropertiesChanged without a Changed signal.
    let mut effective = (**rig.settings.load()).clone();
    effective.speech.language = "ru".to_owned();
    rig.settings.store(Arc::new(effective));
    let mut lang_prop: Option<String> = None;
    let deadline = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < deadline && lang_prop.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        let msg = match tokio::time::timeout(left, futures_lite::StreamExt::next(&mut stream)).await
        {
            Ok(Some(Ok(m))) => m,
            _ => break,
        };
        let header = msg.header();
        let iface = header
            .interface()
            .map(|i| i.to_string())
            .unwrap_or_default();
        let member = header.member().map(|m| m.to_string()).unwrap_or_default();
        if iface == "org.freedesktop.DBus.Properties" && member == "PropertiesChanged" {
            let (target, values, _): (String, HashMap<String, OwnedValue>, Vec<String>) =
                msg.body().deserialize().unwrap();
            if target == ROOT
                && let Some(v) = values.get("UiLanguage")
            {
                lang_prop = Some(String::try_from(v.try_clone().unwrap()).unwrap());
            }
        }
    }
    assert_eq!(lang_prop.as_deref(), Some("ru"));

    // Clearing the delta flips Dirty back to false and bumps the generation.
    let mut clean = snapshot();
    clean.generation = rig.cell.load().generation + 1;
    rig.cell.store(clean);
    let mut cleared: Option<bool> = None;
    let deadline = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < deadline && cleared.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        let msg = match tokio::time::timeout(left, futures_lite::StreamExt::next(&mut stream)).await
        {
            Ok(Some(Ok(m))) => m,
            _ => break,
        };
        let header = msg.header();
        let iface = header
            .interface()
            .map(|i| i.to_string())
            .unwrap_or_default();
        let member = header.member().map(|m| m.to_string()).unwrap_or_default();
        if iface == "org.freedesktop.DBus.Properties" && member == "PropertiesChanged" {
            let (target, values, _): (String, HashMap<String, OwnedValue>, Vec<String>) =
                msg.body().deserialize().unwrap();
            if target == ROOT
                && let Some(v) = values.get("Dirty")
            {
                cleared = Some(bool::try_from(v.try_clone().unwrap()).unwrap());
            }
        }
    }
    assert_eq!(cleared, Some(false));
    stop(&rig, task).await;
}

#[tokio::test]
async fn a_second_server_reports_name_taken_and_the_first_keeps_serving() {
    let bus = PrivateBus::start();
    let rig1 = Rig::new();
    let mut cfg1 = rig1.config();
    cfg1.credentials = Some(TestCreds::constant(Some(uid())));
    let (first, task1) = launch(&bus, cfg1).await;
    assert!(call0(&first, ROOT, "Ping").await.is_ok());

    let rig2 = Rig::new();
    let mut cfg2 = rig2.config();
    cfg2.credentials = Some(TestCreds::constant(Some(uid())));
    let started = Instant::now();
    let outcome = start(&bus.address, cfg2).await;
    assert!(
        matches!(outcome, StartOutcome::NameTaken),
        "unexpected outcome: {outcome:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "DoNotQueue must not wait"
    );
    // The owner still answers.
    let msg = call0(&first, ROOT, "Ping").await.unwrap();
    assert_eq!(msg.body().deserialize::<u32>().unwrap(), VERSION);
    stop(&rig1, task1).await;
}

const PY_CLIENT: &str = r#"
import gi, sys
gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
def call(iface, member, params=None):
    return conn.call_sync("org.gorca.Control1", "/org/gorca/Control1", iface, member,
                          params, None, Gio.DBusCallFlags.NONE, 5000, None)

ping = call("org.gorca.Control1", "Ping").unpack()[0]
keys, sections = call("org.gorca.Control1.Settings", "GetSchema",
                      GLib.Variant("(s)", ("en",))).unpack()
eff = call("org.gorca.Control1.Settings", "GetEffective",
           GLib.Variant("(a{sv}as)", ({}, ["speech.rate"]))).unpack()[0]
dirty = call("org.gorca.Control1.Settings", "Dirty").unpack()[0]
try:
    call("org.gorca.Control1.Settings", "GetLayer", GLib.Variant("(s)", ("x" * 161,)))
    raise SystemExit("expected Invalid error")
except GLib.Error as e:
    remote = Gio.DBusError.get_remote_error(e)
    if remote != "org.gorca.Control1.Error.Invalid":
        raise SystemExit("wrong remote error: %s" % remote)
loop = GLib.MainLoop()
seen = []
def on_changed(c, sender, path, iface, signal, params):
    seen.append(params.unpack()[0])
    loop.quit()
conn.signal_subscribe("org.gorca.Control1", "org.gorca.Control1", "Changed",
                      "/org/gorca/Control1", None, Gio.DBusSignalFlags.NONE, on_changed)
print("ok ping=%d keys=%d sections=%d eff=%s dirty=%d" %
      (ping, len(keys), len(sections), sorted(eff.keys()), len(dirty)), flush=True)
GLib.timeout_add(4000, lambda: (loop.quit(), False)[1])
loop.run()
if not seen:
    raise SystemExit("no Changed signal")
print("changed=" + ",".join(seen[0]), flush=True)
"#;

#[tokio::test]
async fn python_client_smoke_over_a_private_bus() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let mut cfg = rig.config();
    cfg.credentials = Some(TestCreds::constant(Some(uid())));
    let (client, task) = launch(&bus, cfg).await;
    let mut child = Command::new("/usr/bin/python3")
        .arg("-c")
        .arg(PY_CLIENT)
        .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("/usr/bin/python3 with PyGObject is required");
    let stdout = child.stdout.take().unwrap();
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let reader = tokio::task::spawn_blocking(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let _ = ready_tx.send(line.trim().to_owned());
        let mut rest = String::new();
        reader.read_to_string(&mut rest).unwrap();
        rest
    });
    let first = ready_rx.await.unwrap();
    assert!(
        first.starts_with("ok ping=1 ")
            && first.contains("speech.rate")
            && first.contains("dirty=0"),
        "python first line: {first:?}"
    );
    // Trigger a dirty delta while the Python client waits on Changed.
    let snap = rig.cell.load();
    let dirty = ctl::plan_control_set(
        &snap,
        &ControlTarget::Global,
        &ctl::key_ref(&snap, "speech.rate").unwrap(),
        Value::Int(55),
    )
    .unwrap();
    rig.cell.store(dirty);
    rig.changed.notify(ChangedKinds::SETTINGS);
    let rest = reader.await.unwrap();
    let status = child.wait().unwrap();
    let mut stderr = String::new();
    if let Some(mut e) = child.stderr.take() {
        e.read_to_string(&mut stderr).unwrap();
    }
    assert!(
        status.success(),
        "python client failed: {stderr}\nstdout: {first}\n{rest}"
    );
    let changed_line = rest
        .lines()
        .find(|l| l.starts_with("changed="))
        .expect("Changed line");
    assert!(
        changed_line.contains("settings") && changed_line.contains("profiles"),
        "unexpected Changed kinds: {changed_line}"
    );
    drop(client);
    stop(&rig, task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ctl_cli_smoke_over_a_private_bus() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let (tx, rx) = mpsc::channel(16);
    let ops = Arc::new(Mutex::new(Vec::new()));
    let reader = fake_reader(rx, Arc::clone(&ops)).await;
    let mut cfg = rig.config();
    cfg.credentials = Some(TestCreds::constant(Some(uid())));
    cfg.control = Some(tx);
    let (_client, task) = launch(&bus, cfg).await;
    let bin = env!("CARGO_BIN_EXE_gorca");
    let run = |args: &[&str]| {
        Command::new(bin)
            .arg("ctl")
            .args(args)
            .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
            .output()
            .expect("run gorca ctl")
    };

    let out = run(&["status", "--json"]);
    assert!(
        out.status.success(),
        "ctl status failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status: serde_json::Value = serde_json::from_slice(&out.stdout).expect("status JSON");
    assert_eq!(status["version"], VERSION);
    assert_eq!(status["dirty"], false);

    let out = run(&["get", "speech.rate", "--json"]);
    assert!(
        out.status.success(),
        "ctl get failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let got: serde_json::Value = serde_json::from_slice(&out.stdout).expect("get JSON");
    assert!(got.get("speech.rate").is_some(), "get JSON: {got}");

    let out = run(&["set", "speech.rate", "55"]);
    assert!(
        out.status.success(),
        "ctl set failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        ops.lock().unwrap().contains(&ControlOp::Set {
            target: "global".to_owned(),
            key: "speech.rate".to_owned(),
            value: Value::Int(55),
        }),
        "ctl set did not reach the reader"
    );

    let out = run(&["set", "no.such.key", "1", "--json"]);
    assert_eq!(out.status.code(), Some(1), "unknown key must exit 1");
    let diags: serde_json::Value = serde_json::from_slice(&out.stdout).expect("diag JSON");
    assert!(
        diags
            .as_array()
            .is_some_and(|a| a.iter().any(|d| d["code"] == "unknown-key")),
        "unknown-key diagnostics: {diags}"
    );

    let out = run(&["extensions", "enable", "ext-foo", "--json"]);
    assert_eq!(out.status.code(), Some(0));

    reader.abort();
    stop(&rig, task).await;
}

#[tokio::test]
async fn settings_launch_falls_back_to_plain_spawn_and_forwards_page() {
    let bus = PrivateBus::start();
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("args.txt");
    let script = dir.path().join("gorca-settings");
    std::fs::write(
        &script,
        "#!/bin/sh\n: > \"$GORCA_TEST_MARKER\"\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$GORCA_TEST_MARKER\"; done\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_gorca"))
        .args(["settings", "diagnostics"])
        .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
        .env("GORCA_SETTINGS_BIN", &script)
        .env("GORCA_TEST_MARKER", &marker)
        .output()
        .expect("run gorca settings");
    assert!(
        out.status.success(),
        "gorca settings failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while !marker.is_file() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let text = std::fs::read_to_string(&marker).expect("settings binary was not spawned");
    assert_eq!(text.trim(), "--page=diagnostics");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_launch_prefers_shell_helper_and_forwards_page() {
    let bus = PrivateBus::start();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _srv = zbus::connection::Builder::address(bus.address.as_str())
        .unwrap()
        .serve_at(
            "/org/gorca/ShellHelper",
            FakeSettingsHelper {
                calls: Arc::clone(&calls),
            },
        )
        .unwrap()
        .name("org.gorca.ShellHelper")
        .unwrap()
        .name("org.gnome.Shell")
        .unwrap()
        .build()
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("spawned.txt");
    let script = dir.path().join("gorca-settings");
    std::fs::write(&script, "#!/bin/sh\n: > \"$GORCA_TEST_MARKER\"\n").unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_gorca"))
        .args(["settings", "diagnostics"])
        .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
        .env("GORCA_SETTINGS_BIN", &script)
        .env("GORCA_TEST_MARKER", &marker)
        .output()
        .expect("run gorca settings");
    assert!(
        out.status.success(),
        "gorca settings failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[(
            "org.gorca.Settings.desktop".to_owned(),
            "diagnostics".to_owned()
        )]
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !marker.exists(),
        "helper path must not also spawn the binary"
    );
}

#[tokio::test]
async fn set_safe_mode_writes_the_marker_and_restart_ends_the_runtime() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let state_dir = tempfile::tempdir().unwrap();
    let mut cfg = rig.config();
    cfg.layout.state_dir = Some(state_dir.path().to_path_buf());
    cfg.credentials = Some(TestCreds::constant(Some(uid())));
    let (client, task) = launch(&bus, cfg).await;
    let msg = call_raw(&client, ROOT, "SetSafeMode", &(true,))
        .await
        .unwrap();
    let diags: Vec<(String, String, String, String)> = msg.body().deserialize().unwrap();
    assert!(
        diags
            .iter()
            .any(|d| d.1 == "warning" && d.0 == "restart-required"),
        "expected restart-required warning, got {diags:?}"
    );
    let marker = std::fs::read_to_string(state_dir.path().join("session.toml")).unwrap();
    assert!(marker.contains("safe_mode = true"), "marker: {marker}");
    let msg = call0(&client, ROOT, "Restart").await.unwrap();
    let diags: Vec<(String, String, String, String)> = msg.body().deserialize().unwrap();
    assert!(diags.is_empty());
    assert!(rig.restart_requested.load(Ordering::SeqCst));
    let finished = tokio::time::timeout(Duration::from_secs(3), task).await;
    assert!(finished.is_ok(), "Restart must stop the runtime");
    assert!(
        rig.shutdown.is_cancelled(),
        "Restart cancels the daemon shutdown token"
    );
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct XmlIface {
    methods: std::collections::BTreeMap<String, Vec<XmlArg>>,
    signals: std::collections::BTreeMap<String, Vec<XmlArg>>,
    properties: std::collections::BTreeMap<String, (String, String)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct XmlArg {
    name: String,
    ty: String,
    dir: String,
}

fn xml_attrs(tag: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let bytes = tag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] as char).is_ascii_whitespace() {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len() && !(bytes[i] as char).is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        if key_start == i {
            break;
        }
        let key = tag[key_start..i].to_owned();
        while i < bytes.len() && ((bytes[i] as char).is_ascii_whitespace() || bytes[i] == b'=') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'"' {
            break;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != b'"' {
            i += 1;
        }
        out.insert(key, tag[val_start..i].to_owned());
        i += 1;
    }
    out
}

fn parse_control_xml(xml: &str) -> std::collections::BTreeMap<String, XmlIface> {
    let mut text = xml.to_owned();
    while let Some(a) = text.find("<!--") {
        if let Some(b) = text[a..].find("-->") {
            text.replace_range(a..a + b + 3, "");
        } else {
            break;
        }
    }
    let mut out = std::collections::BTreeMap::new();
    let mut pos = 0;
    while let Some(open_rel) = text[pos..].find("<interface") {
        let open = pos + open_rel;
        let open_end = text[open..].find('>').unwrap() + open;
        let attrs = xml_attrs(&text[open + "<interface".len()..open_end]);
        let close = text[open_end..].find("</interface>").unwrap() + open_end;
        let body = &text[open_end + 1..close];
        let name = attrs.get("name").cloned().unwrap_or_default();
        if name.starts_with("org.gorca.Control1") {
            let mut iface = XmlIface::default();
            let mut current_method: Option<(String, Vec<XmlArg>)> = None;
            let mut current_signal: Option<(String, Vec<XmlArg>)> = None;
            let mut cur = 0;
            while let Some(rel) = body[cur..].find('<') {
                let lt = cur + rel;
                let gt = body[lt..].find('>').unwrap() + lt;
                let raw = body[lt + 1..gt].trim();
                cur = gt + 1;
                if raw.is_empty() {
                    continue;
                }
                if let Some(rest) = raw.strip_prefix('/') {
                    let tag = rest.split_whitespace().next().unwrap_or("");
                    if tag == "method" {
                        if let Some((mname, args)) = current_method.take() {
                            iface.methods.insert(mname, args);
                        }
                    } else if tag == "signal"
                        && let Some((sname, args)) = current_signal.take()
                    {
                        iface.signals.insert(sname, args);
                    }
                    continue;
                }
                let self_closing = raw.ends_with('/');
                let inner = raw.trim_end_matches('/').trim();
                let tag = inner.split_whitespace().next().unwrap_or("");
                let attrs = xml_attrs(inner);
                match tag {
                    "method" => {
                        current_method =
                            Some((attrs.get("name").cloned().unwrap_or_default(), Vec::new()));
                    }
                    "signal" => {
                        current_signal =
                            Some((attrs.get("name").cloned().unwrap_or_default(), Vec::new()));
                    }
                    "arg" => {
                        let dir = attrs.get("direction").cloned().unwrap_or_else(|| {
                            if current_signal.is_some() {
                                "out".to_owned()
                            } else {
                                "in".to_owned()
                            }
                        });
                        let arg = XmlArg {
                            name: attrs.get("name").cloned().unwrap_or_default(),
                            ty: attrs.get("type").cloned().unwrap_or_default(),
                            dir,
                        };
                        if let Some((_, args)) = current_method.as_mut() {
                            args.push(arg);
                        } else if let Some((_, args)) = current_signal.as_mut() {
                            args.push(arg);
                        }
                    }
                    "property" if self_closing || !raw.contains("</property>") => {
                        let pname = attrs.get("name").cloned().unwrap_or_default();
                        let ty = attrs.get("type").cloned().unwrap_or_default();
                        let access = attrs.get("access").cloned().unwrap_or_default();
                        iface.properties.insert(pname, (ty, access));
                    }
                    _ => {}
                }
            }
            out.insert(name, iface);
        }
        pos = close + "</interface>".len();
    }
    out
}

#[tokio::test]
async fn introspection_matches_the_published_xml() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let mut cfg = rig.config();
    cfg.credentials = Some(TestCreds::constant(Some(uid())));
    let (client, task) = launch(&bus, cfg).await;
    let msg = call_method(
        &client,
        dl(),
        CONTROL1_NAME,
        CONTROL1_PATH,
        "org.freedesktop.DBus.Introspectable",
        "Introspect",
        &(),
    )
    .await
    .unwrap();
    let actual_xml: String = msg.body().deserialize().unwrap();
    let expected_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/gorca-settings/org.gorca.Control1.xml");
    let expected_xml = std::fs::read_to_string(&expected_path).unwrap();
    let expected = parse_control_xml(&expected_xml);
    let actual = parse_control_xml(&actual_xml);
    assert_eq!(
        expected.len(),
        8,
        "expected XML has eight Control1 interfaces"
    );
    assert_eq!(
        actual.keys().collect::<Vec<_>>(),
        expected.keys().collect::<Vec<_>>()
    );
    for (name, want) in &expected {
        let got = &actual[name];
        assert_eq!(got.methods, want.methods, "methods of {name}");
        assert_eq!(got.signals, want.signals, "signals of {name}");
        assert_eq!(got.properties, want.properties, "properties of {name}");
    }
    stop(&rig, task).await;
}

#[tokio::test]
async fn profile_dictionary_writes_refuse_with_save_pending_when_the_profile_is_dirty() {
    let bus = PrivateBus::start();
    let rig = Rig::new();
    let view = ControlReadView {
        dictionaries: vec![DictInfoWire {
            id: "profile:firefox".to_owned(),
            kind: "profile".to_owned(),
            path: "profiles/firefox.toml".to_owned(),
            rules: 0,
            writable: true,
            active: true,
            diags: Vec::new(),
        }],
        ..ControlReadView::default()
    };
    rig.read_view.store(Arc::new(view));
    let snap = rig.cell.load();
    let key = ctl::key_ref(&snap, "speech.rate").unwrap();
    let dirty = ctl::plan_control_set(
        &snap,
        &ControlTarget::Profile("firefox".to_owned()),
        &key,
        Value::Int(55),
    )
    .unwrap();
    rig.cell.store(dirty);
    let mut cfg = rig.config();
    cfg.credentials = Some(TestCreds::constant(Some(uid())));
    let (client, task) = launch(&bus, cfg).await;
    let mut rule = HashMap::new();
    rule.insert("pattern".to_owned(), leaf_str("foo"));
    rule.insert("replace".to_owned(), leaf_str("bar"));
    let msg = call_raw(&client, DICTIONARIES, "PutRule", &("profile:firefox", rule))
        .await
        .unwrap();
    let (rule_id, diags): (u32, Vec<(String, String, String, String)>) =
        msg.body().deserialize().unwrap();
    assert_eq!(rule_id, 0, "{diags:?}");
    assert!(
        diags
            .iter()
            .any(|d| d.0 == "save-pending" && d.1 == "error" && d.2 == "profile:firefox"),
        "expected save-pending for a dirty profile, got {diags:?}"
    );
    stop(&rig, task).await;
}
