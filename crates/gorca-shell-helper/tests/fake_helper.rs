// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper client against a fake `org.gorca.ShellHelper` on a private `dbus-daemon`
//! (ADR-0025 MO-2): probe and availability, owner check (MI-7), `not-after`, deadlines, queue
//! rules (EX-3), expiry after a stall (C-1), error mapping. Skips when `dbus-daemon` is missing.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test support code

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gorca_output_api::{
    Button, ButtonAct, ClickCount, ClickOpts, IfCovered, OutcomeKind, PointTarget, PointerAvail,
    PointerError, PointerSink,
};
use gorca_rt::{Deadline, monotonic_ns, watch};
use gorca_shell_helper::{
    ActivationAction, ActivationClient, ActivationError, ActivationOutcome, ClipboardClient,
    ClipboardError, ClipboardOwnerChanged, MAX_CLIPBOARD_BYTES, PageDelivery, SETTINGS_DESKTOP_ID,
    ShellHelperClient,
};
use zbus::zvariant::{OwnedValue, Value};

// ---- private bus -------------------------------------------------------------------------

struct Bus {
    child: Child,
    address: String,
}

impl Bus {
    fn start() -> Option<Self> {
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        std::fs::create_dir_all(&dir).ok()?;
        let cfg = dir.join(format!("shell-helper-bus-{}.conf", std::process::id()));
        std::fs::write(
            &cfg,
            format!(
                "<busconfig><type>session</type><listen>unix:dir={}</listen><auth>EXTERNAL</auth>\
                 <policy context=\"default\"><allow send_destination=\"*\"/><allow own=\"*\"/>\
                 <allow receive_sender=\"*\"/></policy></busconfig>",
                dir.display()
            ),
        )
        .ok()?;
        let mut child = Command::new("dbus-daemon")
            .arg("--config-file")
            .arg(&cfg)
            .args(["--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut line = String::new();
        BufReader::new(child.stdout.take()?)
            .read_line(&mut line)
            .ok()?;
        let address = line.trim().to_owned();
        if address.is_empty() {
            let _ = child.kill();
            return None;
        }
        Some(Self { child, address })
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        // Our own child only (spawned above); nothing is matched by name.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn connect(address: &str) -> zbus::Connection {
    zbus::connection::Builder::address(address)
        .unwrap()
        .method_timeout(Duration::from_secs(10))
        .build()
        .await
        .unwrap()
}

// ---- the fake helper ---------------------------------------------------------------------

#[derive(Default)]
struct State {
    version: u32,
    caps: Vec<String>,
    /// Pretend the Shell is stalled: every call sleeps this long before running.
    stall: Duration,
    /// `Ping` and everything else answers AccessDenied.
    deny: bool,
    /// `Error.Failed` text for injecting calls.
    fail: Option<String>,
    /// Every call: (method, args summary).
    calls: Vec<String>,
    /// `not-after` of the last injecting call minus the monotonic clock when it arrived (us).
    last_not_after_ahead_us: Option<i64>,
    /// Injections that were actually performed (not expired).
    injected: u32,
    held: u32,
    pointer_window: u64,
    windows: Vec<HashMap<String, OwnedValue>>,
    monitors: Vec<HashMap<String, OwnedValue>>,
    /// `ActivateApp` answers `Error.Failed` with this text when set.
    activate_fail: Option<String>,
    /// The next `ActivateApp` answers `rate:` once, then succeeds.
    activate_rate_once: bool,
    activate_action: Option<String>,
    activate_window: u64,
    activate_page: Option<String>,
    /// Clipboard text stored by `SetClipboardText`; `GetClipboardText` returns it (empty when none).
    clipboard: Option<String>,
    /// Clipboard calls answer `Error.Failed` with this text when set.
    clipboard_fail: Option<String>,
    /// The next clipboard call answers `rate:` once, then succeeds.
    clipboard_rate_once: bool,
}

#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "org.gorca.ShellHelper.Error")]
enum HelperErr {
    #[zbus(error)]
    ZBus(zbus::Error),
    AccessDenied(String),
    Failed(String),
}

#[derive(Clone)]
struct Fake(Arc<Mutex<State>>);

impl Fake {
    fn new(version: u32, caps: &[&str]) -> Self {
        Self(Arc::new(Mutex::new(State {
            version,
            caps: caps.iter().map(|s| (*s).to_owned()).collect(),
            pointer_window: 42,
            ..State::default()
        })))
    }

    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.0.lock().unwrap())
    }

    async fn gate(&self, name: &str) -> Result<(), HelperErr> {
        let (stall, deny) = self.with(|s| {
            s.calls.push(name.to_owned());
            (s.stall, s.deny)
        });
        if !stall.is_zero() {
            tokio::time::sleep(stall).await;
        }
        if deny {
            return Err(HelperErr::AccessDenied("not allow-listed".to_owned()));
        }
        Ok(())
    }

    fn outcome(
        &self,
        opts: &HashMap<String, OwnedValue>,
        x: f64,
        y: f64,
    ) -> Result<HashMap<String, OwnedValue>, HelperErr> {
        let not_after = opts
            .get("not-after")
            .and_then(|v| v.downcast_ref::<i64>().ok())
            .ok_or_else(|| HelperErr::Failed("bad-args: not-after required".to_owned()))?;
        let now = i64::try_from(monotonic_ns() / 1000).unwrap_or(0);
        if let Some(f) = self.with(|s| s.fail.clone()) {
            return Err(HelperErr::Failed(f));
        }
        let expired = now > not_after;
        self.with(|s| {
            s.last_not_after_ahead_us = Some(not_after - now);
            if !expired {
                s.injected += 1;
            }
        });
        let ov = |v: Value<'_>| OwnedValue::try_from(v).unwrap();
        let mut m = HashMap::new();
        m.insert("x".to_owned(), ov(Value::from(x)));
        m.insert("y".to_owned(), ov(Value::from(y)));
        m.insert("window-at".to_owned(), ov(Value::from(0_u64)));
        m.insert("occluded".to_owned(), ov(Value::from(false)));
        m.insert("clamped".to_owned(), ov(Value::from(false)));
        m.insert(
            "outcome".to_owned(),
            ov(Value::from(if expired { "expired" } else { "done" })),
        );
        m.insert("held".to_owned(), ov(Value::from(self.with(|s| s.held))));
        Ok(m)
    }
}

#[zbus::interface(name = "org.gorca.ShellHelper")]
impl Fake {
    async fn ping(&self) -> Result<u32, HelperErr> {
        self.gate("Ping").await?;
        Ok(self.with(|s| s.version))
    }

    async fn capabilities(&self) -> Result<Vec<String>, HelperErr> {
        self.gate("Capabilities").await?;
        Ok(self.with(|s| s.caps.clone()))
    }

    async fn get_windows(&self) -> Result<Vec<HashMap<String, OwnedValue>>, HelperErr> {
        self.gate("GetWindows").await?;
        Ok(self.with(|s| s.windows.clone()))
    }

    async fn get_monitors(&self) -> Result<Vec<HashMap<String, OwnedValue>>, HelperErr> {
        self.gate("GetMonitors").await?;
        Ok(self.with(|s| s.monitors.clone()))
    }

    async fn get_pointer(&self) -> Result<HashMap<String, OwnedValue>, HelperErr> {
        self.gate("GetPointer").await?;
        let ov = |v: Value<'_>| OwnedValue::try_from(v).unwrap();
        let mut m = HashMap::new();
        m.insert("x".to_owned(), ov(Value::from(10.0_f64)));
        m.insert("y".to_owned(), ov(Value::from(20.0_f64)));
        m.insert(
            "window".to_owned(),
            ov(Value::from(self.with(|s| s.pointer_window))),
        );
        m.insert("wx".to_owned(), ov(Value::from(1.0_f64)));
        m.insert("wy".to_owned(), ov(Value::from(2.0_f64)));
        m.insert("monitor".to_owned(), ov(Value::from(0_i32)));
        Ok(m)
    }

    async fn pointer_move(
        &self,
        window: u64,
        origin: &str,
        x: f64,
        y: f64,
        opts: HashMap<String, OwnedValue>,
    ) -> Result<HashMap<String, OwnedValue>, HelperErr> {
        self.gate(&format!("PointerMove {window} {origin} {x} {y}"))
            .await?;
        self.outcome(&opts, x, y)
    }

    #[allow(clippy::too_many_arguments)]
    async fn pointer_click_at(
        &self,
        window: u64,
        origin: &str,
        x: f64,
        y: f64,
        button: u32,
        opts: HashMap<String, OwnedValue>,
    ) -> Result<HashMap<String, OwnedValue>, HelperErr> {
        let mut keys: Vec<&String> = opts.keys().collect();
        keys.sort();
        self.gate(&format!(
            "PointerClickAt {window} {origin} {x} {y} b{button} {keys:?}"
        ))
        .await?;
        self.outcome(&opts, x, y)
    }

    async fn pointer_button(
        &self,
        button: u32,
        action: &str,
        opts: HashMap<String, OwnedValue>,
    ) -> Result<HashMap<String, OwnedValue>, HelperErr> {
        self.gate(&format!("PointerButton b{button} {action}"))
            .await?;
        let bit = 1 << (button - 1);
        self.with(|s| match action {
            "press" => s.held |= bit,
            "release" => s.held &= !bit,
            _ => {}
        });
        self.outcome(&opts, 0.0, 0.0)
    }

    async fn pointer_release(&self) -> Result<u32, HelperErr> {
        self.gate("PointerRelease").await?;
        Ok(self.with(|s| {
            let n = s.held.count_ones();
            s.held = 0;
            n
        }))
    }

    async fn activate_app(
        &self,
        desktop_id: String,
        page: String,
    ) -> Result<HashMap<String, OwnedValue>, HelperErr> {
        self.gate(&format!("ActivateApp {desktop_id} {page}"))
            .await?;
        let (rate, fail, action, window, page_state) = self.with(|s| {
            let rate = s.activate_rate_once;
            s.activate_rate_once = false;
            (
                rate,
                s.activate_fail.clone(),
                s.activate_action.clone(),
                s.activate_window,
                s.activate_page.clone(),
            )
        });
        if rate {
            return Err(HelperErr::Failed("rate: slow down".to_owned()));
        }
        if let Some(f) = fail {
            return Err(HelperErr::Failed(f));
        }
        let action = action.unwrap_or_else(|| "launched".to_owned());
        let page_state = page_state.unwrap_or_else(|| {
            if page.is_empty() {
                "none".to_owned()
            } else {
                "scheduled".to_owned()
            }
        });
        let ovs = |v: &str| OwnedValue::try_from(Value::from(v)).unwrap();
        let mut m = HashMap::new();
        m.insert("action".to_owned(), ovs(action.as_str()));
        m.insert(
            "window".to_owned(),
            OwnedValue::try_from(Value::from(window)).unwrap(),
        );
        m.insert("page".to_owned(), ovs(page_state.as_str()));
        Ok(m)
    }

    async fn set_clipboard_text(&self, text: String) -> Result<(), HelperErr> {
        self.gate(&format!("SetClipboardText {} bytes", text.len()))
            .await?;
        let (rate, fail) = self.with(|s| {
            let rate = s.clipboard_rate_once;
            s.clipboard_rate_once = false;
            (rate, s.clipboard_fail.clone())
        });
        if rate {
            return Err(HelperErr::Failed("rate: slow down".to_owned()));
        }
        if let Some(f) = fail {
            return Err(HelperErr::Failed(f));
        }
        self.with(|s| s.clipboard = Some(text));
        Ok(())
    }

    async fn get_clipboard_text(&self) -> Result<String, HelperErr> {
        self.gate("GetClipboardText").await?;
        let (rate, fail) = self.with(|s| {
            let rate = s.clipboard_rate_once;
            s.clipboard_rate_once = false;
            (rate, s.clipboard_fail.clone())
        });
        if rate {
            return Err(HelperErr::Failed("rate: slow down".to_owned()));
        }
        if let Some(f) = fail {
            return Err(HelperErr::Failed(f));
        }
        Ok(self.with(|s| s.clipboard.clone().unwrap_or_default()))
    }

    #[zbus(signal)]
    async fn clipboard_owner_changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::Result<()>;
}

/// A fake that owns both `org.gorca.ShellHelper` and `org.gnome.Shell` (the owners match).
async fn serve(address: &str, fake: &Fake, names: &[&str]) -> zbus::Connection {
    let mut b = zbus::connection::Builder::address(address)
        .unwrap()
        .serve_at("/org/gorca/ShellHelper", fake.clone())
        .unwrap();
    for n in names {
        b = b.name(*n).unwrap();
    }
    b.build().await.unwrap()
}

const BOTH: [&str; 2] = ["org.gorca.ShellHelper", "org.gnome.Shell"];

// ---- helpers -----------------------------------------------------------------------------

async fn wait_avail(
    rx: &mut watch::Receiver<PointerAvail>,
    want: impl Fn(PointerAvail) -> bool,
    secs: u64,
) -> PointerAvail {
    let r = tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            let cur = *rx.borrow_and_update();
            if want(cur) {
                return cur;
            }
            if rx.changed().await.is_err() {
                return *rx.borrow();
            }
        }
    })
    .await;
    r.unwrap_or_else(|_| *rx.borrow())
}

fn dl(ms: u64) -> Deadline {
    Deadline(Instant::now() + Duration::from_millis(ms))
}

macro_rules! bus_or_skip {
    () => {
        match Bus::start() {
            Some(b) => b,
            None => {
                eprintln!("skipped: dbus-daemon unavailable");
                return;
            }
        }
    };
}

async fn ready_client(
    bus: &Bus,
    fake: &Fake,
) -> (ShellHelperClient, zbus::Connection, zbus::Connection) {
    let srv = serve(&bus.address, fake, &BOTH).await;
    let conn = connect(&bus.address).await;
    let (client, _task) = ShellHelperClient::start(conn.clone());
    let mut rx = client.availability();
    let a = wait_avail(&mut rx, PointerAvail::can_call, 5).await;
    assert_eq!(a, PointerAvail::Ready { version: 2 });
    (client, srv, conn)
}

// ---- availability --------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absent_then_ready_then_absent_again_with_the_owner() {
    let bus = bus_or_skip!();
    let conn = connect(&bus.address).await;
    let (client, _t) = ShellHelperClient::start(conn);
    let mut rx = client.availability();
    assert_eq!(*rx.borrow(), PointerAvail::Absent);
    let fake = Fake::new(2, &["capture", "pointer"]);
    let srv = serve(&bus.address, &fake, &BOTH).await;
    assert_eq!(
        wait_avail(&mut rx, PointerAvail::can_call, 5).await,
        PointerAvail::Ready { version: 2 }
    );
    drop(srv); // helper hot reload / shell restart: the owner vanishes
    assert_eq!(
        wait_avail(&mut rx, |a| a == PointerAvail::Absent, 5).await,
        PointerAvail::Absent
    );
    // a new owner (the extension reloaded) is picked up again
    let _srv2 = serve(&bus.address, &fake, &BOTH).await;
    assert_eq!(
        wait_avail(&mut rx, PointerAvail::can_call, 5).await,
        PointerAvail::Ready { version: 2 }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_squatter_owning_the_helper_name_is_never_called() {
    let bus = bus_or_skip!();
    let squatter = Fake::new(2, &["capture", "pointer"]);
    let _s1 = serve(&bus.address, &squatter, &["org.gorca.ShellHelper"]).await;
    let shell = Fake::new(2, &[]);
    let _s2 = serve(&bus.address, &shell, &["org.gnome.Shell"]).await;
    let (client, _t) = ShellHelperClient::start(connect(&bus.address).await);
    let mut rx = client.availability();
    assert_eq!(
        wait_avail(&mut rx, |a| a == PointerAvail::Squatted, 5).await,
        PointerAvail::Squatted
    );
    let r = client.position(dl(500)).await;
    assert_eq!(
        r.unwrap_err(),
        PointerError::Unavailable(PointerAvail::Squatted)
    );
    assert!(
        squatter.with(|s| s.calls.is_empty()),
        "no call may reach a squatter"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn too_old_no_cap_and_denied_are_distinguished() {
    for (fake, want) in [
        (
            Fake::new(1, &["capture"]),
            PointerAvail::TooOld { version: 1 },
        ),
        (Fake::new(2, &["capture"]), PointerAvail::NoCap),
        (
            {
                let f = Fake::new(2, &["capture", "pointer"]);
                f.with(|s| s.deny = true);
                f
            },
            PointerAvail::Denied,
        ),
    ] {
        let bus = bus_or_skip!();
        let _srv = serve(&bus.address, &fake, &BOTH).await;
        let (client, _t) = ShellHelperClient::start(connect(&bus.address).await);
        let mut rx = client.availability();
        assert_eq!(wait_avail(&mut rx, |a| a == want, 5).await, want);
        assert!(!want.gate_open());
        // Fixing the allow-list is noticed by the poll or by any later probe; here the owner edit is
        // simulated by flipping the fake and waiting for the 10 s poll would be slow, so only the
        // refusal is asserted.
        assert_eq!(
            client.position(dl(300)).await.unwrap_err(),
            PointerError::Unavailable(want)
        );
    }
}

// ---- calls ---------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn click_at_a_stage_point_sends_the_wire_request_with_not_after() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    let opts = ClickOpts {
        if_covered: IfCovered::Proceed,
        count: ClickCount::Two,
    };
    let o = client
        .click_at(
            PointTarget::Stage { x: 12.5, y: 40.0 },
            Button::Right,
            opts,
            dl(150),
        )
        .await
        .unwrap();
    assert_eq!(o.kind, OutcomeKind::Done);
    assert_eq!((o.x, o.y), (12.5, 40.0));
    let calls = fake.with(|s| s.calls.clone());
    let last = calls.last().unwrap();
    assert!(
        last.starts_with("PointerClickAt 0 stage 12.5 40 b3"),
        "{last}"
    );
    assert!(
        last.contains("count") && last.contains("if-occluded") && last.contains("not-after"),
        "{last}"
    );
    let ahead = fake.with(|s| s.last_not_after_ahead_us).unwrap();
    assert!(
        (0..=150_000).contains(&ahead),
        "not-after must be within the call deadline, was {ahead} us ahead"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn buttons_release_and_position_round_trip() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    let o = client
        .button(Button::Left, ButtonAct::Press, dl(300))
        .await
        .unwrap();
    assert!(o.holds(Button::Left));
    let o = client
        .button(Button::Right, ButtonAct::Press, dl(300))
        .await
        .unwrap();
    assert!(o.holds(Button::Left) && o.holds(Button::Right));
    assert_eq!(client.release_all(dl(300)).await.unwrap(), 2);
    let p = client.position(dl(300)).await.unwrap();
    assert_eq!((p.window, p.monitor), (42, 0));
    client
        .button(Button::Left, ButtonAct::DoubleClick, dl(300))
        .await
        .unwrap();
    let calls = fake.with(|s| s.calls.clone());
    assert!(calls.iter().any(|c| c == "PointerButton b1 click"));
}

fn ov(v: Value<'_>) -> OwnedValue {
    OwnedValue::try_from(v).unwrap()
}

fn window_row(
    id: u64,
    pid: u32,
    title: &str,
    frame: (i32, i32, i32, i32),
    buffer: (i32, i32, i32, i32),
) -> HashMap<String, OwnedValue> {
    let mut m = HashMap::new();
    m.insert("id".to_owned(), ov(Value::from(id)));
    m.insert("pid".to_owned(), ov(Value::from(pid)));
    m.insert("title".to_owned(), ov(Value::from(title)));
    m.insert("client-type".to_owned(), ov(Value::from("wayland")));
    for (p, r) in [("frame", frame), ("buffer", buffer)] {
        m.insert(format!("{p}-x"), ov(Value::from(r.0)));
        m.insert(format!("{p}-y"), ov(Value::from(r.1)));
        m.insert(format!("{p}-w"), ov(Value::from(r.2)));
        m.insert(format!("{p}-h"), ov(Value::from(r.3)));
    }
    m.insert("monitor".to_owned(), ov(Value::from(0_i32)));
    m.insert("focused".to_owned(), ov(Value::from(true)));
    m.insert("minimized".to_owned(), ov(Value::from(false)));
    m.insert("visible".to_owned(), ov(Value::from(true)));
    m
}

fn monitor_row(scale: f64) -> HashMap<String, OwnedValue> {
    let mut m = HashMap::new();
    m.insert("index".to_owned(), ov(Value::from(0_i32)));
    m.insert("scale".to_owned(), ov(Value::from(scale)));
    m.insert("x-scale".to_owned(), ov(Value::from(scale.ceil())));
    m
}

fn hint(
    pid: u32,
    size: (i32, i32),
    cs: gorca_output_api::ChildSpace,
) -> gorca_output_api::ToplevelHint {
    gorca_output_api::ToplevelHint {
        pid,
        title: Arc::from("T"),
        atspi_origin: (0, 0),
        atspi_size: size,
        child_space: cs,
        pid_is_proxy: false,
        active: false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_window_target_is_matched_and_clicked_in_window_coordinates() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    fake.with(|s| {
        s.windows = vec![
            window_row(7, 100, "T", (300, 200, 500, 400), (286, 188, 528, 429)),
            window_row(8, 555, "other", (0, 0, 500, 400), (0, 0, 500, 400)),
        ];
        s.monitors = vec![monitor_row(1.0)];
    });
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    let top = hint(100, (500, 400), gorca_output_api::ChildSpace::Toplevel);
    let o = client
        .click_at(
            PointTarget::Window {
                top: top.clone(),
                x: 46.0,
                y: 314.0,
            },
            Button::Left,
            ClickOpts::default(),
            dl(300),
        )
        .await
        .unwrap();
    assert_eq!(o.kind, OutcomeKind::Done);
    let calls = fake.with(|s| s.calls.clone());
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("PointerClickAt 7 frame 46 314 b1")),
        "{calls:?}"
    );
    // a move uses the same matching
    client
        .move_to(
            PointTarget::Window {
                top,
                x: 10.0,
                y: 20.0,
            },
            ClickOpts::default(),
            dl(300),
        )
        .await
        .unwrap();
    assert!(fake.with(|s| {
        s.calls
            .iter()
            .any(|c| c.starts_with("PointerMove 7 frame 10 20"))
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_pixel_children_are_divided_by_the_monitor_scale() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    fake.with(|s| {
        s.windows = vec![window_row(9, 5, "T", (0, 32, 960, 688), (0, 32, 960, 688))];
        s.monitors = vec![monitor_row(1.25)];
    });
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    let top = hint(5, (960, 688), gorca_output_api::ChildSpace::DevicePixels);
    client
        .click_at(
            PointTarget::Window {
                top,
                x: 375.0,
                y: 358.0,
            },
            Button::Left,
            ClickOpts::default(),
            dl(300),
        )
        .await
        .unwrap();
    assert!(
        fake.with(|s| s
            .calls
            .iter()
            .any(|c| c.starts_with("PointerClickAt 9 frame 300 286.4"))),
        "{:?}",
        fake.with(|s| s.calls.clone())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unmatched_or_ambiguous_toplevel_is_no_location_and_nothing_is_clicked() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    fake.with(|s| {
        s.windows = vec![
            window_row(1, 100, "A", (0, 0, 500, 400), (0, 0, 500, 400)),
            window_row(2, 100, "B", (50, 50, 500, 400), (50, 50, 500, 400)),
        ];
        for w in &mut s.windows {
            w.insert("focused".to_owned(), ov(Value::from(false)));
            w.insert("title".to_owned(), ov(Value::from("same")));
        }
        s.monitors = vec![monitor_row(1.0)];
    });
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    // two equal windows nothing tells apart
    let r = client
        .click_at(
            PointTarget::Window {
                top: hint(100, (500, 400), gorca_output_api::ChildSpace::Toplevel),
                x: 1.0,
                y: 1.0,
            },
            Button::Left,
            ClickOpts::default(),
            dl(300),
        )
        .await;
    assert_eq!(r.unwrap_err(), PointerError::NoLocation);
    // no window of that size at all
    let r = client
        .click_at(
            PointTarget::Window {
                top: hint(100, (123, 456), gorca_output_api::ChildSpace::Toplevel),
                x: 1.0,
                y: 1.0,
            },
            Button::Left,
            ClickOpts::default(),
            dl(300),
        )
        .await;
    assert_eq!(r.unwrap_err(), PointerError::NoLocation);
    assert!(
        fake.with(|s| !s
            .calls
            .iter()
            .any(|c| c.starts_with("PointerClickAt") || c.starts_with("PointerMove"))),
        "no injection without a match"
    );
    assert_eq!(
        *client.availability().borrow(),
        PointerAvail::Ready { version: 2 },
        "a failed match is not a helper failure"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pointer_window_reads_the_pointer_and_the_window_row_in_one_call() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    fake.with(|s| {
        s.windows = vec![window_row(
            42,
            100,
            "T",
            (300, 200, 500, 400),
            (286, 188, 528, 429),
        )];
        s.monitors = vec![monitor_row(1.25)];
    });
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    let w = client.pointer_window(dl(500)).await.unwrap();
    assert_eq!((w.pos.x, w.pos.y, w.pos.window), (10.0, 20.0, 42));
    let win = w.window.unwrap();
    assert_eq!(
        (win.id, win.pid, &*win.title, win.wayland),
        (42, 100, "T", true)
    );
    assert_eq!(win.frame, (300, 200, 500, 400));
    assert_eq!(win.buffer, (286, 188, 528, 429));
    assert_eq!((win.scale, win.x_scale), (1.25, 2.0));
    assert!(win.visible && !win.minimized && win.focused);
    let calls = fake.with(|s| s.calls.clone());
    assert!(calls.contains(&"GetPointer".to_owned()));
    assert!(calls.contains(&"GetWindows".to_owned()));
    assert!(calls.contains(&"GetMonitors".to_owned()));
    // Shell UI under the pointer: no window row is fetched.
    fake.with(|s| s.pointer_window = 0);
    let calls_before = fake.with(|s| s.calls.len());
    let w = client.pointer_window(dl(500)).await.unwrap();
    assert_eq!((w.pos.window, w.window), (0, None));
    let after = fake.with(|s| s.calls[calls_before..].to_vec());
    assert_eq!(after, vec!["GetPointer".to_owned()]);
    // A window id without a row is NoLocation, never a guess.
    fake.with(|s| s.pointer_window = 77);
    assert_eq!(
        client.pointer_window(dl(500)).await.unwrap_err(),
        PointerError::NoLocation
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_errors_map_to_pointer_errors() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    for (text, want) in [
        ("locked: session is locked", PointerError::Locked),
        ("busy: another caller holds a button", PointerError::Busy),
        (
            "rate: pointer rate limit exceeded",
            PointerError::RateLimited,
        ),
        ("no-window: no such window 5", PointerError::NoWindow),
    ] {
        fake.with(|s| s.fail = Some(text.to_owned()));
        let r = client
            .click_at(
                PointTarget::Stage { x: 1.0, y: 1.0 },
                Button::Left,
                ClickOpts::default(),
                dl(300),
            )
            .await;
        assert_eq!(r.unwrap_err(), want, "{text}");
    }
    // These are answers of a live helper: the availability stays Ready.
    assert_eq!(
        *client.availability().borrow(),
        PointerAvail::Ready { version: 2 }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn access_denied_on_a_call_reprobes_and_closes_the_gate() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    fake.with(|s| s.deny = true); // the owner removed gorca from the allow-list
    let r = client
        .click_at(
            PointTarget::Stage { x: 1.0, y: 1.0 },
            Button::Left,
            ClickOpts::default(),
            dl(300),
        )
        .await;
    assert_eq!(r.unwrap_err(), PointerError::Denied);
    let mut rx = client.availability();
    assert_eq!(
        wait_avail(&mut rx, |a| a == PointerAvail::Denied, 5).await,
        PointerAvail::Denied
    );
}

// ---- stalls: deadlines, overdue stop, expiry, unresponsive ----------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_shell_times_out_drops_the_queue_and_injects_nothing_late() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    let client = Arc::new(client);
    fake.with(|s| s.stall = Duration::from_millis(500));
    let injected0 = fake.with(|s| s.injected);

    let t0 = Instant::now();
    let c1 = {
        let c = Arc::clone(&client);
        tokio::spawn(async move {
            c.click_at(
                PointTarget::Stage { x: 1.0, y: 1.0 },
                Button::Left,
                ClickOpts::default(),
                dl(150),
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    let c2 = {
        let c = Arc::clone(&client);
        tokio::spawn(async move {
            c.click_at(
                PointTarget::Stage { x: 2.0, y: 2.0 },
                Button::Left,
                ClickOpts::default(),
                dl(5_000),
            )
            .await
        })
    };
    let r1 = c1.await.unwrap();
    assert_eq!(r1.unwrap_err(), PointerError::Timeout);
    assert!(
        t0.elapsed() < Duration::from_millis(350),
        "caller waited {:?}",
        t0.elapsed()
    );
    // the waiting request is dropped, not dispatched, with NotResponding
    assert_eq!(c2.await.unwrap().unwrap_err(), PointerError::NotResponding);
    // new requests are refused while the call is overdue
    let r3 = client
        .click_at(
            PointTarget::Stage { x: 3.0, y: 3.0 },
            Button::Left,
            ClickOpts::default(),
            dl(300),
        )
        .await;
    assert_eq!(r3.unwrap_err(), PointerError::NotResponding);
    // the Shell wakes up, runs the stale click after its not-after: nothing is injected
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        fake.with(|s| s.injected),
        injected0,
        "no click may be injected after not-after"
    );
    // the late answer (outcome expired) ended the overdue state
    fake.with(|s| s.stall = Duration::ZERO);
    let mut ok = None;
    for _ in 0..30 {
        let r = client
            .click_at(
                PointTarget::Stage { x: 4.0, y: 4.0 },
                Button::Left,
                ClickOpts::default(),
                dl(300),
            )
            .await;
        if let Ok(o) = r {
            ok = Some(o);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(ok.map(|o| o.kind), Some(OutcomeKind::Done));
    assert_eq!(fake.with(|s| s.injected), injected0 + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_misses_make_it_unresponsive_keep_the_gate_and_recover_by_probe() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    let mut rx = client.availability();
    fake.with(|s| s.stall = Duration::from_millis(400));
    for i in 0..3 {
        let r = client
            .click_at(
                PointTarget::Stage { x: 1.0, y: 1.0 },
                Button::Left,
                ClickOpts::default(),
                dl(100),
            )
            .await;
        assert!(r.is_err(), "miss {i}: {r:?}");
        // wait for the overdue call to end so the next one is dispatched
        tokio::time::sleep(Duration::from_millis(900)).await;
    }
    let a = wait_avail(&mut rx, |a| a == PointerAvail::Unresponsive, 5).await;
    assert_eq!(a, PointerAvail::Unresponsive);
    assert!(a.gate_open(), "C-3: the gate stays open");
    let calls_before = fake.with(|s| s.calls.len());
    let r = client
        .click_at(
            PointTarget::Stage { x: 1.0, y: 1.0 },
            Button::Left,
            ClickOpts::default(),
            dl(300),
        )
        .await;
    assert_eq!(r.unwrap_err(), PointerError::NotResponding);
    assert_eq!(
        fake.with(|s| s.calls.len()),
        calls_before,
        "no helper call while unresponsive"
    );
    // the Shell recovers: the re-probe (2 s) finds it
    fake.with(|s| s.stall = Duration::ZERO);
    assert_eq!(
        wait_avail(&mut rx, PointerAvail::can_call, 8).await,
        PointerAvail::Ready { version: 2 }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_queue_holds_one_in_flight_plus_four_and_refuses_the_rest() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    let client = Arc::new(client);
    fake.with(|s| s.stall = Duration::from_millis(50));
    let mut tasks = Vec::new();
    for i in 0..8 {
        let c = Arc::clone(&client);
        tasks.push(tokio::spawn(async move {
            c.click_at(
                PointTarget::Stage {
                    x: f64::from(i),
                    y: 1.0,
                },
                Button::Left,
                ClickOpts::default(),
                dl(10_000),
            )
            .await
        }));
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let mut ok = 0;
    let mut busy = 0;
    for t in tasks {
        match t.await.unwrap() {
            Ok(_) => ok += 1,
            Err(PointerError::Busy) => busy += 1,
            Err(e) => panic!("unexpected {e:?}"),
        }
    }
    assert_eq!(ok + busy, 8);
    assert!((5..=6).contains(&ok) && busy >= 2, "ok={ok} busy={busy}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_name_taken_after_the_check_never_receives_a_call() {
    let bus = bus_or_skip!();
    let legit = Fake::new(2, &["capture", "pointer"]);
    let srv = serve(&bus.address, &legit, &BOTH).await;
    let (client, _t) = ShellHelperClient::start(connect(&bus.address).await);
    let mut rx = client.availability();
    assert_eq!(
        wait_avail(&mut rx, PointerAvail::can_call, 5).await,
        PointerAvail::Ready { version: 2 }
    );
    // The check passed. A call is in flight (the Shell is slow) with four more queued behind it. While it
    // is stuck, the helper name changes hands: the legitimate owner lets go of it and an attacker (not the
    // Shell) takes it. The queued calls are dispatched around the moment the actor learns about it: sent to
    // the well-known name some of them would reach the attacker; sent to the pinned unique name none can.
    let client = Arc::new(client);
    legit.with(|s| s.stall = Duration::from_millis(300));
    let mut tasks = Vec::new();
    for i in 0..5 {
        let c = Arc::clone(&client);
        tasks.push(tokio::spawn(async move {
            c.click_at(
                PointTarget::Stage {
                    x: f64::from(i),
                    y: 1.0,
                },
                Button::Left,
                ClickOpts::default(),
                dl(5_000),
            )
            .await
        }));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let evil = Fake::new(2, &["capture", "pointer"]);
    srv.release_name("org.gorca.ShellHelper").await.unwrap();
    let attacker = serve(&bus.address, &evil, &["org.gorca.ShellHelper"]).await;
    legit.with(|s| s.stall = Duration::ZERO);
    for t in tasks {
        let _ = t.await.unwrap();
    }
    for i in 0..20 {
        let _ = client
            .click_at(
                PointTarget::Stage {
                    x: f64::from(i),
                    y: 1.0,
                },
                Button::Left,
                ClickOpts::default(),
                dl(300),
            )
            .await;
        let _ = client.position(dl(300)).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        evil.with(|s| s.calls.is_empty()),
        "the attacker received {:?}",
        evil.with(|s| s.calls.clone())
    );
    assert_eq!(
        wait_avail(&mut rx, |a| a == PointerAvail::Squatted, 5).await,
        PointerAvail::Squatted
    );
    assert_eq!(
        client.position(dl(300)).await.unwrap_err(),
        PointerError::Unavailable(PointerAvail::Squatted)
    );
    assert!(evil.with(|s| s.calls.is_empty()));
    drop(attacker);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_releases_a_held_button_on_the_shared_connection() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    let srv = serve(&bus.address, &fake, &BOTH).await;
    let conn = connect(&bus.address).await;
    let (client, task) = ShellHelperClient::start(conn.clone());
    let mut rx = client.availability();
    wait_avail(&mut rx, PointerAvail::can_call, 5).await;
    let o = client
        .button(Button::Left, ButtonAct::Press, dl(300))
        .await
        .unwrap();
    assert!(o.holds(Button::Left));
    assert_eq!(fake.with(|s| s.held), 1);
    // gorca shuts down; the connection stays open (it is shared), so the helper cannot see a name vanish
    client.shutdown();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fake.with(|s| s.held),
        0,
        "the held button must be released on shutdown"
    );
    assert!(fake.with(|s| s.calls.iter().any(|c| c == "PointerRelease")));
    drop(conn);
    drop(srv);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn caller_deadlines_are_clamped_to_500_ms() {
    let bus = bus_or_skip!();
    let fake = Fake::new(2, &["capture", "pointer"]);
    let (client, _srv, _conn) = ready_client(&bus, &fake).await;
    fake.with(|s| s.stall = Duration::from_millis(1500));
    let t0 = Instant::now();
    let r = client.position(dl(60_000)).await;
    assert_eq!(r.unwrap_err(), PointerError::Timeout);
    assert!(
        t0.elapsed() < Duration::from_millis(800),
        "waited {:?}",
        t0.elapsed()
    );
}

// ---- activation client ---------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activation_raised_and_launched_decode_and_forward_page() {
    let bus = bus_or_skip!();
    let fake = Fake::new(3, &["capture", "pointer", "activate"]);
    let _srv = serve(&bus.address, &fake, &BOTH).await;
    let client = ActivationClient::new(connect(&bus.address).await);

    // fresh launch with a page: Shell's launch path + scheduled forwarding
    let out = client
        .activate_app(SETTINGS_DESKTOP_ID, Some("speech"), dl(1000))
        .await
        .unwrap();
    assert_eq!(
        out,
        ActivationOutcome {
            action: ActivationAction::Launched,
            window: None,
            page: PageDelivery::Scheduled,
        }
    );
    // existing window: raise + immediate forwarding
    fake.with(|s| {
        s.activate_action = Some("raised".to_owned());
        s.activate_window = 77;
        s.activate_page = Some("sent".to_owned());
    });
    let out = client
        .activate_app(SETTINGS_DESKTOP_ID, Some("speech"), dl(1000))
        .await
        .unwrap();
    assert_eq!(
        out,
        ActivationOutcome {
            action: ActivationAction::Raised,
            window: Some(77),
            page: PageDelivery::Sent,
        }
    );
    // no page
    fake.with(|s| {
        s.activate_action = Some("launched".to_owned());
        s.activate_window = 0;
        s.activate_page = None;
    });
    let out = client
        .activate_app(SETTINGS_DESKTOP_ID, None, dl(1000))
        .await
        .unwrap();
    assert_eq!(
        out,
        ActivationOutcome {
            action: ActivationAction::Launched,
            window: None,
            page: PageDelivery::None,
        }
    );
    let calls = fake.with(|s| s.calls.clone());
    assert_eq!(
        calls,
        vec![
            "ActivateApp org.gorca.Settings.desktop speech".to_owned(),
            "ActivateApp org.gorca.Settings.desktop speech".to_owned(),
            "ActivateApp org.gorca.Settings.desktop ".to_owned(),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activation_maps_helper_errors_and_retries_rate_once() {
    let bus = bus_or_skip!();
    let fake = Fake::new(3, &["capture", "pointer", "activate"]);
    let _srv = serve(&bus.address, &fake, &BOTH).await;
    let client = ActivationClient::new(connect(&bus.address).await);

    // A first-call rate limit is retried once.
    fake.with(|s| s.activate_rate_once = true);
    let out = client
        .activate_app(SETTINGS_DESKTOP_ID, None, dl(2000))
        .await
        .unwrap();
    assert_eq!(out.action, ActivationAction::Launched);
    assert_eq!(fake.with(|s| s.calls.len()), 2);

    // Missing cap / app policy / not allow-listed all answer AccessDenied.
    fake.with(|s| s.deny = true);
    assert_eq!(
        client
            .activate_app(SETTINGS_DESKTOP_ID, None, dl(1000))
            .await,
        Err(ActivationError::Denied)
    );
    fake.with(|s| {
        s.deny = false;
        s.activate_fail = Some("locked: session is locked".to_owned());
    });
    assert_eq!(
        client
            .activate_app(SETTINGS_DESKTOP_ID, None, dl(1000))
            .await,
        Err(ActivationError::Locked)
    );
    fake.with(|s| s.activate_fail = Some("no-app: no such application x.desktop".to_owned()));
    assert_eq!(
        client.activate_app("x.desktop", None, dl(1000)).await,
        Err(ActivationError::NoApp(
            "no such application x.desktop".to_owned()
        ))
    );
    fake.with(|s| s.activate_fail = Some("bad-args: page must be empty".to_owned()));
    assert_eq!(
        client
            .activate_app(SETTINGS_DESKTOP_ID, Some("bad page"), dl(1000))
            .await,
        Err(ActivationError::BadArgs("page must be empty".to_owned()))
    );
    fake.with(|s| s.activate_fail = None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activation_never_calls_a_helper_without_a_shell_owner() {
    let bus = bus_or_skip!();
    let fake = Fake::new(3, &["capture", "pointer", "activate"]);
    // Helper name owned without the Shell name: unavailable, never called.
    let _srv = serve(&bus.address, &fake, &["org.gorca.ShellHelper"]).await;
    let client = ActivationClient::new(connect(&bus.address).await);
    assert!(matches!(
        client
            .activate_app(SETTINGS_DESKTOP_ID, None, dl(500))
            .await,
        Err(ActivationError::Unavailable(_))
    ));
    assert!(fake.with(|s| s.calls.is_empty()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activation_rejects_squatter_and_times_out() {
    let bus = bus_or_skip!();
    let fake = Fake::new(3, &["capture", "pointer", "activate"]);
    let srv = serve(&bus.address, &fake, &BOTH).await;
    let client = ActivationClient::new(connect(&bus.address).await);
    // A stalled helper call is cut at the deadline.
    fake.with(|s| s.stall = Duration::from_millis(300));
    assert_eq!(
        client.activate_app(SETTINGS_DESKTOP_ID, None, dl(50)).await,
        Err(ActivationError::Timeout)
    );
    fake.with(|s| s.stall = Duration::ZERO);
    // After the Shell name moves to another connection, the helper is no longer trusted.
    drop(srv);
    let fake2 = Fake::new(3, &["capture", "pointer", "activate"]);
    let _srv2 = serve(&bus.address, &fake2, &["org.gorca.ShellHelper"]).await;
    let _shell = zbus::connection::Builder::address(bus.address.as_str())
        .unwrap()
        .name("org.gnome.Shell")
        .unwrap()
        .build()
        .await
        .unwrap();
    assert!(matches!(
        client
            .activate_app(SETTINGS_DESKTOP_ID, None, dl(500))
            .await,
        Err(ActivationError::Unavailable(_))
    ));
    assert!(fake2.with(|s| s.calls.is_empty()));
}

// ---- clipboard client (helper v4, ADR-0034 2.6) --------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_round_trips_boundary_and_maps_errors() {
    let bus = bus_or_skip!();
    let fake = Fake::new(4, &["capture", "clipboard"]);
    let _srv = serve(&bus.address, &fake, &BOTH).await;
    let client = ClipboardClient::new(connect(&bus.address).await);

    client.set_text("hello я😀", dl(1000)).await.unwrap();
    assert_eq!(client.get_text(dl(1000)).await.unwrap(), "hello я😀");
    client.set_text("", dl(1000)).await.unwrap();
    assert_eq!(client.get_text(dl(1000)).await.unwrap(), "");
    assert_eq!(
        fake.with(|s| s.calls.clone()),
        vec![
            "SetClipboardText 12 bytes".to_owned(),
            "GetClipboardText".to_owned(),
            "SetClipboardText 0 bytes".to_owned(),
            "GetClipboardText".to_owned(),
        ]
    );

    // The 4 MiB limit is inclusive and the client rejects over-limit text without any call.
    let exact = "a".repeat(MAX_CLIPBOARD_BYTES);
    client.set_text(&exact, dl(3000)).await.unwrap();
    assert_eq!(
        client.get_text(dl(3000)).await.unwrap().len(),
        MAX_CLIPBOARD_BYTES
    );
    drop(exact);
    let over = "a".repeat(MAX_CLIPBOARD_BYTES + 1);
    let before = fake.with(|s| s.calls.len());
    assert!(matches!(
        client.set_text(&over, dl(1000)).await,
        Err(ClipboardError::TooLarge(_))
    ));
    assert_eq!(fake.with(|s| s.calls.len()), before);
    drop(over);

    // A helper reply over the limit is refused by the client too (defence in depth).
    fake.with(|s| s.clipboard = Some("b".repeat(MAX_CLIPBOARD_BYTES + 1)));
    assert!(matches!(
        client.get_text(dl(3000)).await,
        Err(ClipboardError::TooLarge(_))
    ));
    fake.with(|s| s.clipboard = None);

    // Helper errors map to typed errors.
    fake.with(|s| s.deny = true);
    assert_eq!(
        client.set_text("x", dl(1000)).await,
        Err(ClipboardError::Denied)
    );
    assert_eq!(client.get_text(dl(1000)).await, Err(ClipboardError::Denied));
    fake.with(|s| s.deny = false);

    for (msg, check) in [
        ("locked: session is locked", ClipboardError::Locked),
        (
            "too-large: text is 4194305 bytes; limit is 4194304",
            ClipboardError::TooLarge("text is 4194305 bytes; limit is 4194304".to_owned()),
        ),
        (
            "busy: clipboard read timed out",
            ClipboardError::Busy("clipboard read timed out".to_owned()),
        ),
        (
            "disabled: helper is shutting down",
            ClipboardError::Unavailable("helper is shutting down".to_owned()),
        ),
    ] {
        fake.with(|s| s.clipboard_fail = Some(msg.to_owned()));
        assert_eq!(client.get_text(dl(1000)).await, Err(check));
    }
    fake.with(|s| s.clipboard_fail = Some("bad-args: text must be a string".to_owned()));
    assert_eq!(
        client.set_text("x", dl(1000)).await,
        Err(ClipboardError::BadArgs("text must be a string".to_owned()))
    );
    fake.with(|s| s.clipboard_fail = Some("something else".to_owned()));
    assert!(matches!(
        client.get_text(dl(1000)).await,
        Err(ClipboardError::Failed(_))
    ));

    // A first-call rate limit is retried once and succeeds.
    fake.with(|s| {
        s.clipboard_fail = None;
        s.clipboard_rate_once = true;
    });
    let before = fake.with(|s| s.calls.len());
    client.set_text("after-rate", dl(2000)).await.unwrap();
    assert_eq!(fake.with(|s| s.calls.len()), before + 2);
    assert_eq!(client.get_text(dl(1000)).await.unwrap(), "after-rate");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_calls_are_cut_at_the_deadline() {
    let bus = bus_or_skip!();
    let fake = Fake::new(4, &["capture", "clipboard"]);
    let _srv = serve(&bus.address, &fake, &BOTH).await;
    let client = ClipboardClient::new(connect(&bus.address).await);
    fake.with(|s| s.stall = Duration::from_millis(400));

    let t0 = Instant::now();
    assert_eq!(
        client.set_text("too late", dl(50)).await,
        Err(ClipboardError::Timeout)
    );
    assert!(
        t0.elapsed() < Duration::from_millis(900),
        "{:?}",
        t0.elapsed()
    );

    // Wait for the stalled handler to finish so the next call sees a clean server.
    tokio::time::sleep(Duration::from_millis(450)).await;
    let t0 = Instant::now();
    assert_eq!(client.get_text(dl(50)).await, Err(ClipboardError::Timeout));
    assert!(
        t0.elapsed() < Duration::from_millis(900),
        "{:?}",
        t0.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_never_calls_a_helper_without_a_shell_owner() {
    let bus = bus_or_skip!();
    let fake = Fake::new(4, &["capture", "clipboard"]);
    let _srv = serve(&bus.address, &fake, &["org.gorca.ShellHelper"]).await;
    let client = ClipboardClient::new(connect(&bus.address).await);
    assert!(matches!(
        client.set_text("x", dl(500)).await,
        Err(ClipboardError::Unavailable(_))
    ));
    assert!(matches!(
        client.get_text(dl(500)).await,
        Err(ClipboardError::Unavailable(_))
    ));
    assert!(matches!(
        client.subscribe_owner_changed(dl(500)).await,
        Err(ClipboardError::Unavailable(_))
    ));
    assert!(fake.with(|s| s.calls.is_empty()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_owner_watch_receives_only_verified_helper_signals() {
    let bus = bus_or_skip!();
    let fake = Fake::new(4, &["capture", "clipboard"]);
    let srv = serve(&bus.address, &fake, &BOTH).await;
    let client = ClipboardClient::new(connect(&bus.address).await);
    let mut watch = client.subscribe_owner_changed(dl(1000)).await.unwrap();
    let iface = srv
        .object_server()
        .interface::<_, Fake>("/org/gorca/ShellHelper")
        .await
        .unwrap();

    Fake::clipboard_owner_changed(iface.signal_emitter())
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), watch.next())
            .await
            .unwrap(),
        Some(ClipboardOwnerChanged)
    );

    // A spoofed signal from another connection is ignored: the watcher must not resolve.
    let attacker = connect(&bus.address).await;
    let emitter =
        zbus::object_server::SignalEmitter::new(&attacker, "/org/gorca/ShellHelper").unwrap();
    emitter
        .emit("org.gorca.ShellHelper", "ClipboardOwnerChanged", &())
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(200), watch.next())
            .await
            .is_err()
    );

    // The real helper's signal then arrives.
    Fake::clipboard_owner_changed(iface.signal_emitter())
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), watch.next())
            .await
            .unwrap(),
        Some(ClipboardOwnerChanged)
    );
}
