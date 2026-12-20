// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon's clipboard sink (ADR-0021, ADR-0034 section 2.6): [`ClipboardSink`] over the
//! GNOME Shell helper v4 clipboard client (`gorca_shell_helper::ClipboardClient`).
//!
//! The core owns the one clipboard queue, the 500 ms write / 250 ms read deadlines and the
//! sensitive-speech and history rules. This adapter only forwards each request under the deadline
//! the core chose, maps the helper's errors one-to-one onto [`ClipError`] (discarding the helper's
//! message strings and never logging content), and converts the helper's content-free
//! `ClipboardOwnerChanged` signal into `notify` callbacks for the Reader.
//!
//! [`ClipboardSink::watch_owner`] returns a cancel-safe future owned by the Reader loop: it
//! installs the signal match rule and loops `ClipboardOwnerWatch::next`, retrying with bounded
//! backoff on failure or stream end, and renewing the subscription periodically so a helper that
//! was disabled and enabled again (a new unique owner name) is picked up too. It never spawns a
//! task of its own.
//!
//! Installation (`wire_clipboard`) must run before anything clones the core's shared state. It is
//! off in shadow mode (read-only) and when there is no session bus; if the bus cannot be reached
//! the sink stays uninstalled and every request answers "clipboard not available", never failing
//! startup. Safe mode still wires it: the sink is core functionality and the helper lives outside
//! gorca's extension host; without the helper each request just answers Unavailable.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_core::{ClipError, ClipText, ClipboardSink, Core};
use gorca_rt::{BoxFuture, Deadline};
use gorca_shell_helper::{ClipboardClient, ClipboardError, ClipboardOwnerWatch};

use crate::Options;

/// Deadline of one owner-watch subscription attempt. The owner check makes two `GetNameOwner`
/// calls (each bounded to 500 ms by the client), so allow a little slack.
const WATCH_DEADLINE: Duration = Duration::from_secs(2);
/// The owner subscription is renewed this often so a helper reload (new unique owner name) is
/// noticed instead of leaving the watcher bound to a name that no longer exists.
const WATCH_RENEW: Duration = Duration::from_secs(5);
/// First pause after a failed subscription or a closed signal stream; doubles up to the maximum.
const WATCH_RETRY_MIN: Duration = Duration::from_millis(200);
const WATCH_RETRY_MAX: Duration = Duration::from_secs(5);
/// Bound of the one-time session-bus connection at startup.
const CONNECT_DEADLINE: Duration = Duration::from_secs(5);

/// `ClipboardSink` backed by the GNOME Shell helper's v4 clipboard methods.
pub(crate) struct ShellHelperClipboard {
    client: ClipboardClient,
}

impl ShellHelperClipboard {
    pub(crate) fn new(client: ClipboardClient) -> Self {
        Self { client }
    }
}

impl ClipboardSink for ShellHelperClipboard {
    fn set_text(
        &self,
        _req: u64,
        text: ClipText,
        deadline: Deadline,
    ) -> BoxFuture<'static, Result<(), ClipError>> {
        let client = self.client.clone();
        Box::pin(async move {
            client
                .set_text(text.as_str(), deadline)
                .await
                .map_err(|e| map_error(&e))
        })
    }

    fn get_text(
        &self,
        _req: u64,
        deadline: Deadline,
    ) -> BoxFuture<'static, Result<ClipText, ClipError>> {
        let client = self.client.clone();
        Box::pin(async move {
            let text = client.get_text(deadline).await.map_err(|e| map_error(&e))?;
            // The helper enforces the same 4 MiB bound; ClipText::new is the last line of defence
            // and never lets an oversized string into the core.
            ClipText::new(text)
        })
    }

    fn watch_owner(&self, notify: Arc<dyn Fn() + Send + Sync>) -> BoxFuture<'static, ()> {
        let client = self.client.clone();
        Box::pin(async move {
            watch_owner_loop(client, notify, WATCH_RENEW, WATCH_DEADLINE).await;
        })
    }
}

/// What happened while installing a replacement owner watch alongside the active one.
enum RenewOutcome {
    /// The new subscription is live (the old one may have ended in the meantime).
    Replaced(Box<ClipboardOwnerWatch>),
    /// The new subscription failed but the old watch is still active; keep it.
    KeptOld,
    /// The new subscription failed and the old watch ended while waiting.
    OldEnded,
}

async fn subscribe_owner(
    client: &ClipboardClient,
    deadline: Duration,
    backoff: &mut Duration,
) -> ClipboardOwnerWatch {
    loop {
        let dl = Deadline(Instant::now() + deadline);
        match client.subscribe_owner_changed(dl).await {
            Ok(watch) => {
                *backoff = WATCH_RETRY_MIN;
                return watch;
            }
            Err(e) => {
                tracing::debug!(
                    reason = error_kind(&e),
                    "clipboard owner watch unavailable; retrying"
                );
                tokio::time::sleep(*backoff).await;
                *backoff = (*backoff * 2).min(WATCH_RETRY_MAX);
            }
        }
    }
}

/// Install the next owner subscription while still servicing the current one, so a signal that
/// arrives during the resubscription window is not lost. The old and new match rules overlap
/// until the new watch is ready (a short duplicate delivery is harmless: `notify` is idempotent).
async fn renew_owner(
    client: &ClipboardClient,
    watch: &mut ClipboardOwnerWatch,
    notify: &Arc<dyn Fn() + Send + Sync>,
    deadline: Duration,
) -> RenewOutcome {
    let dl = Deadline(Instant::now() + deadline);
    let pending = client.subscribe_owner_changed(dl);
    tokio::pin!(pending);
    let mut old_ended = false;
    let result = loop {
        tokio::select! {
            biased;
            result = &mut pending => break result,
            next = watch.next(), if !old_ended => match next {
                Some(_) => notify(),
                None => old_ended = true,
            },
        }
    };
    match result {
        Ok(watch) => RenewOutcome::Replaced(Box::new(watch)),
        Err(e) => {
            tracing::debug!(
                reason = error_kind(&e),
                old_ended,
                "clipboard owner watch renewal failed"
            );
            if old_ended {
                RenewOutcome::OldEnded
            } else {
                RenewOutcome::KeptOld
            }
        }
    }
}

/// Drive the owner watch: initial subscription with exponential backoff, then renew on a timer
/// without dropping the active subscription before its replacement is ready.
async fn watch_owner_loop(
    client: ClipboardClient,
    notify: Arc<dyn Fn() + Send + Sync>,
    renew_every: Duration,
    deadline: Duration,
) {
    let mut backoff = WATCH_RETRY_MIN;
    let mut watch = subscribe_owner(&client, deadline, &mut backoff).await;
    loop {
        let renew = tokio::time::sleep(renew_every);
        tokio::pin!(renew);
        let ended = loop {
            tokio::select! {
                biased;
                next = watch.next() => match next {
                    Some(_) => notify(),
                    None => break true,
                },
                () = &mut renew => {
                    match renew_owner(&client, &mut watch, &notify, deadline).await {
                        RenewOutcome::Replaced(next) => {
                            watch = *next;
                            backoff = WATCH_RETRY_MIN;
                        }
                        RenewOutcome::KeptOld => {}
                        RenewOutcome::OldEnded => break true,
                    }
                    break false;
                }
            }
        };
        if ended {
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(WATCH_RETRY_MAX);
            watch = subscribe_owner(&client, deadline, &mut backoff).await;
        }
    }
}

/// Map a helper client error onto the core error one-to-one. The helper strings are dropped: no
/// text or server message may travel into the core, its speech or its logs.
fn map_error(e: &ClipboardError) -> ClipError {
    match e {
        ClipboardError::Denied => ClipError::Denied,
        ClipboardError::Locked => ClipError::Locked,
        ClipboardError::RateLimited => ClipError::RateLimited,
        ClipboardError::Busy(_) => ClipError::Busy,
        ClipboardError::BadArgs(_) => ClipError::BadArgs,
        ClipboardError::TooLarge(_) => ClipError::TooLarge,
        ClipboardError::Unavailable(_) => ClipError::Unavailable,
        ClipboardError::Unsupported => ClipError::Unsupported,
        ClipboardError::Timeout => ClipError::Timeout,
        ClipboardError::Failed(_) => ClipError::Failed,
    }
}

/// A content-free classification of a helper error for the debug log (never its message).
fn error_kind(e: &ClipboardError) -> &'static str {
    match e {
        ClipboardError::Denied => "denied",
        ClipboardError::Locked => "locked",
        ClipboardError::RateLimited => "rate-limited",
        ClipboardError::Busy(_) => "busy",
        ClipboardError::BadArgs(_) => "bad-args",
        ClipboardError::TooLarge(_) => "too-large",
        ClipboardError::Unavailable(_) => "unavailable",
        ClipboardError::Unsupported => "unsupported",
        ClipboardError::Timeout => "timeout",
        ClipboardError::Failed(_) => "failed",
    }
}

/// Install the Shell helper clipboard sink on the core (ADR-0021, ADR-0034 section 2.6). Must run
/// before anything clones the core's shared state and before `Core::run`. Never fails startup: a
/// missing session bus or unreachable bus leaves the sink uninstalled, and the core answers
/// `Unavailable` ("clipboard not available") to every copy and read.
pub(crate) async fn wire_clipboard(core: Core, opts: &Options) -> Core {
    match build_sink(opts).await {
        Some(sink) => core.with_clipboard_sink(sink),
        None => core,
    }
}

async fn build_sink(opts: &Options) -> Option<Arc<dyn ClipboardSink>> {
    if opts.shadow {
        return None;
    }
    let Some(address) = opts.session_address.clone() else {
        tracing::info!(
            "clipboard: no session bus address; virtual copy and clipboard reads are unavailable"
        );
        return None;
    };
    gorca_rt::guard::check(&address);
    let built = async {
        zbus::connection::Builder::address(address.as_str())?
            .max_queued(gorca_dbus::MAX_QUEUED)
            // Above the helper client's call deadlines.
            .method_timeout(Duration::from_secs(10))
            .build()
            .await
    };
    let deadline = Deadline(Instant::now() + CONNECT_DEADLINE);
    let conn = match gorca_rt::with_deadline(deadline, built).await {
        Ok(Ok(conn)) => conn,
        Ok(Err(e)) => {
            tracing::warn!(
                error = %e,
                "clipboard: cannot connect to the session bus; virtual copy and clipboard reads are unavailable"
            );
            return None;
        }
        Err(_) => {
            tracing::warn!(
                "clipboard: the session bus did not answer; virtual copy and clipboard reads are unavailable"
            );
            return None;
        }
    };
    let sink = ShellHelperClipboard::new(ClipboardClient::new(conn));
    Some(Arc::new(sink))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use gorca_shell_helper::MAX_CLIPBOARD_BYTES;

    const CANARY: &str = "GORCA_S9B_CANARY_d41f";
    const BOTH: [&str; 2] = ["org.gorca.ShellHelper", "org.gnome.Shell"];

    // ---- private dbus-daemon (test-local; never the session bus) ----------------------------

    struct Bus {
        child: Child,
        address: String,
        dir: std::path::PathBuf,
    }

    impl Bus {
        fn start() -> Option<Self> {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("gorca-daemon-clip-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).ok()?;
            let cfg = dir.join("bus.conf");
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
                let _ = child.wait();
                return None;
            }
            Some(Self {
                child,
                address,
                dir,
            })
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    macro_rules! bus_or_skip {
        () => {{
            let Some(b) = Bus::start() else {
                eprintln!("skipped: dbus-daemon unavailable");
                return;
            };
            b
        }};
    }

    async fn connect(address: &str) -> zbus::Connection {
        zbus::connection::Builder::address(address)
            .unwrap()
            .method_timeout(Duration::from_secs(10))
            .build()
            .await
            .unwrap()
    }

    fn dl(ms: u64) -> Deadline {
        Deadline(Instant::now() + Duration::from_millis(ms))
    }

    // ---- fake helper ------------------------------------------------------------------------

    #[derive(Default)]
    struct State {
        clipboard: Option<String>,
        deny: bool,
        fail: Option<String>,
        rate_once: bool,
        stall: Duration,
        calls: Vec<String>,
    }

    #[derive(zbus::DBusError, Debug)]
    #[zbus(prefix = "org.gorca.ShellHelper.Error")]
    enum HelperErr {
        #[zbus(error)]
        ZBus(zbus::Error),
        AccessDenied(String),
        Failed(String),
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<State>>);

    impl Fake {
        fn new() -> Self {
            Self::default()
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
    }

    #[zbus::interface(name = "org.gorca.ShellHelper")]
    impl Fake {
        async fn set_clipboard_text(&self, text: String) -> Result<(), HelperErr> {
            self.gate(&format!("SetClipboardText {} bytes", text.len()))
                .await?;
            let (rate, fail) = self.with(|s| {
                let rate = s.rate_once;
                s.rate_once = false;
                (rate, s.fail.clone())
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
                let rate = s.rate_once;
                s.rate_once = false;
                (rate, s.fail.clone())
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

    async fn sink_for(bus: &Bus) -> ShellHelperClipboard {
        ShellHelperClipboard::new(ClipboardClient::new(connect(&bus.address).await))
    }

    async fn test_probe(
        conn: &zbus::Connection,
        member: &str,
    ) -> Result<zbus::Message, gorca_dbus::DbusError> {
        gorca_dbus::call_method(
            conn,
            dl(1000),
            "org.gorca.TestProbe",
            "/org/gorca/TestProbe",
            "org.gorca.TestProbe",
            member,
            &(),
        )
        .await
    }

    // ---- tests ------------------------------------------------------------------------------

    #[test]
    fn helper_errors_map_one_to_one_and_never_carry_helper_strings() {
        let cases = [
            (ClipboardError::Denied, ClipError::Denied),
            (ClipboardError::Locked, ClipError::Locked),
            (ClipboardError::RateLimited, ClipError::RateLimited),
            (ClipboardError::Busy(CANARY.to_owned()), ClipError::Busy),
            (
                ClipboardError::BadArgs(CANARY.to_owned()),
                ClipError::BadArgs,
            ),
            (
                ClipboardError::TooLarge(CANARY.to_owned()),
                ClipError::TooLarge,
            ),
            (
                ClipboardError::Unavailable(CANARY.to_owned()),
                ClipError::Unavailable,
            ),
            (ClipboardError::Unsupported, ClipError::Unsupported),
            (ClipboardError::Timeout, ClipError::Timeout),
            (ClipboardError::Failed(CANARY.to_owned()), ClipError::Failed),
        ];
        for (input, want) in cases {
            let got = map_error(&input);
            assert_eq!(got, want);
            let printed = format!("{got} {got:?}");
            assert!(
                !printed.contains(CANARY),
                "a mapped error leaked helper text: {printed}"
            );
            assert!(!printed.contains("GORCA_"));
        }
        // The debug classification used by the watch log is also content-free.
        for e in [
            ClipboardError::Busy(CANARY.to_owned()),
            ClipboardError::Failed(CANARY.to_owned()),
        ] {
            assert!(!error_kind(&e).contains(CANARY));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sink_round_trips_unicode_and_empty_and_rejects_oversized_reads() {
        let bus = bus_or_skip!();
        let fake = Fake::new();
        let _srv = serve(&bus.address, &fake, &BOTH).await;
        let sink = sink_for(&bus).await;

        for text in ["hello я😀", "", CANARY] {
            sink.set_text(1, ClipText::new(text).unwrap(), dl(500))
                .await
                .unwrap();
            let got = sink.get_text(2, dl(500)).await.unwrap();
            assert_eq!(got.as_str(), text);
            assert_eq!(got.byte_len(), text.len());
        }
        assert!(!format!("{:?}", sink.get_text(3, dl(500)).await.unwrap()).contains(CANARY));

        // A helper reply over the 4 MiB limit is refused by the client and mapped to TooLarge.
        fake.with(|s| s.clipboard = Some("x".repeat(MAX_CLIPBOARD_BYTES + 1)));
        assert_eq!(
            sink.get_text(4, dl(500)).await.unwrap_err(),
            ClipError::TooLarge
        );
        // A failed write leaves the stored text alone.
        fake.with(|s| s.fail = Some("locked: session is locked".to_owned()));
        assert_eq!(
            sink.set_text(5, ClipText::new("new").unwrap(), dl(500))
                .await
                .unwrap_err(),
            ClipError::Locked
        );
        assert!(fake.with(|s| {
            s.clipboard
                .as_ref()
                .is_some_and(|c| c.len() == MAX_CLIPBOARD_BYTES + 1 && c.starts_with('x'))
        }));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sink_maps_wire_errors_and_retries_a_rate_limit_once() {
        let bus = bus_or_skip!();
        let fake = Fake::new();
        let _srv = serve(&bus.address, &fake, &BOTH).await;
        let sink = sink_for(&bus).await;

        for (injected, want) in [
            ("locked: session is locked", ClipError::Locked),
            ("busy: clipboard read timed out", ClipError::Busy),
            ("bad-args: text must be a string", ClipError::BadArgs),
            ("too-large: over", ClipError::TooLarge),
            ("disabled: helper is shutting down", ClipError::Unavailable),
            (
                "something: ", /* with canary below */
                ClipError::Failed,
            ),
        ] {
            let msg = if injected == "something: " {
                format!("something: {CANARY}")
            } else {
                injected.to_owned()
            };
            fake.with(|s| s.fail = Some(msg));
            let got = sink.set_text(1, ClipText::new("x").unwrap(), dl(500)).await;
            assert_eq!(got.unwrap_err(), want, "injected {injected}");
            let got = sink.get_text(2, dl(500)).await;
            assert_eq!(got.unwrap_err(), want, "injected {injected}");
        }
        // AccessDenied on the wire.
        fake.with(|s| {
            s.fail = None;
            s.deny = true;
        });
        assert_eq!(
            sink.set_text(3, ClipText::new("x").unwrap(), dl(500))
                .await
                .unwrap_err(),
            ClipError::Denied
        );
        fake.with(|s| s.deny = false);

        // A first-call rate limit is retried once by the helper client (RATE_RETRY = 250 ms).
        fake.with(|s| s.rate_once = true);
        let calls_before = fake.with(|s| s.calls.len());
        sink.set_text(4, ClipText::new("after-rate").unwrap(), dl(1000))
            .await
            .unwrap();
        assert_eq!(fake.with(|s| s.calls.len()), calls_before + 2);
        assert_eq!(
            sink.get_text(5, dl(500)).await.unwrap().as_str(),
            "after-rate"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sink_cuts_hung_calls_at_the_core_deadline_and_reports_unavailable_without_helper() {
        let bus = bus_or_skip!();
        let fake = Fake::new();
        let srv = serve(&bus.address, &fake, &BOTH).await;
        let sink = sink_for(&bus).await;

        fake.with(|s| s.stall = Duration::from_millis(300));
        let t0 = Instant::now();
        assert_eq!(
            sink.set_text(1, ClipText::new("late").unwrap(), dl(50))
                .await
                .unwrap_err(),
            ClipError::Timeout
        );
        assert!(
            t0.elapsed() < Duration::from_millis(250),
            "write cut at {:?}",
            t0.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(320)).await;
        fake.with(|s| s.stall = Duration::from_millis(300));
        let t0 = Instant::now();
        assert_eq!(
            sink.get_text(2, dl(50)).await.unwrap_err(),
            ClipError::Timeout
        );
        assert!(
            t0.elapsed() < Duration::from_millis(250),
            "read cut at {:?}",
            t0.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(320)).await;

        // No helper on the bus: every request answers Unavailable, never hangs.
        drop(srv);
        let fake2 = Fake::new();
        let _srv2 = serve(&bus.address, &fake2, &["org.gorca.ShellHelper"]).await; // no Shell owner
        let t0 = Instant::now();
        assert_eq!(
            sink.set_text(3, ClipText::new("x").unwrap(), dl(500))
                .await
                .unwrap_err(),
            ClipError::Unavailable
        );
        assert_eq!(
            sink.get_text(4, dl(500)).await.unwrap_err(),
            ClipError::Unavailable
        );
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "unavailable took {:?}",
            t0.elapsed()
        );
        assert!(
            fake2.with(|s| s.calls.is_empty()),
            "a helper without the Shell owner is never called"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn owner_watch_notifies_cancel_safely_and_recovers_after_a_helper_restart() {
        let bus = bus_or_skip!();
        // Start with no helper: subscribe fails until the helper appears, then the watch retries.
        let sink = sink_for(&bus).await;
        let seen = Arc::new(AtomicU64::new(0));
        let notified = Arc::clone(&seen);
        let task = tokio::spawn(sink.watch_owner(Arc::new(move || {
            notified.fetch_add(1, Ordering::SeqCst);
        })));
        tokio::time::sleep(Duration::from_millis(100)).await;

        let fake = Fake::new();
        let srv = serve(&bus.address, &fake, &BOTH).await;
        let iface = srv
            .object_server()
            .interface::<_, Fake>("/org/gorca/ShellHelper")
            .await
            .unwrap();
        // Wait for the retrying watcher to subscribe, then emit two verified signals.
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                Fake::clipboard_owner_changed(iface.signal_emitter())
                    .await
                    .unwrap();
                if seen.load(Ordering::SeqCst) >= 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the owner watch subscribes after the helper appears");
        let first = seen.load(Ordering::SeqCst);
        Fake::clipboard_owner_changed(iface.signal_emitter())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while seen.load(Ordering::SeqCst) <= first {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("each verified signal calls notify");

        // Cancelling the watch future (the runtime drops it) stops the callbacks; dropping it
        // leaves no untracked task behind.
        task.abort();
        let _ = task.await;
        let frozen = seen.load(Ordering::SeqCst);
        Fake::clipboard_owner_changed(iface.signal_emitter())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            seen.load(Ordering::SeqCst),
            frozen,
            "a cancelled owner watch never calls notify again"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn owner_watch_overlapping_renewals_keep_delivering_signals() {
        let bus = bus_or_skip!();
        let fake = Fake::new();
        let srv = serve(&bus.address, &fake, &BOTH).await;
        let sink = sink_for(&bus).await;
        let iface = srv
            .object_server()
            .interface::<_, Fake>("/org/gorca/ShellHelper")
            .await
            .unwrap();
        let seen = Arc::new(AtomicU64::new(0));
        let notified = Arc::clone(&seen);
        let task = tokio::spawn(watch_owner_loop(
            sink.client.clone(),
            Arc::new(move || {
                notified.fetch_add(1, Ordering::SeqCst);
            }),
            Duration::from_millis(120),
            WATCH_DEADLINE,
        ));
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                Fake::clipboard_owner_changed(iface.signal_emitter())
                    .await
                    .unwrap();
                if seen.load(Ordering::SeqCst) >= 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("initial subscription");
        // Several renewals happen during this window; the active subscription keeps working.
        let before = seen.load(Ordering::SeqCst);
        for _ in 0..20 {
            Fake::clipboard_owner_changed(iface.signal_emitter())
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let after = seen.load(Ordering::SeqCst);
        assert!(
            after >= before + 12,
            "signals kept arriving across renewals: {before} -> {after}"
        );
        task.abort();
        let _ = task.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn owner_watch_renews_after_helper_disable_and_re_enable() {
        let bus = bus_or_skip!();
        let fake = Fake::new();
        let srv = serve(&bus.address, &fake, &BOTH).await;
        let sink = sink_for(&bus).await;
        let seen = Arc::new(AtomicU64::new(0));
        let notified = Arc::clone(&seen);
        let task = tokio::spawn(sink.watch_owner(Arc::new(move || {
            notified.fetch_add(1, Ordering::SeqCst);
        })));
        let iface = srv
            .object_server()
            .interface::<_, Fake>("/org/gorca/ShellHelper")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                Fake::clipboard_owner_changed(iface.signal_emitter())
                    .await
                    .unwrap();
                if seen.load(Ordering::SeqCst) >= 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("initial subscription");

        // Helper disabled and re-enabled: a new connection owns both names (new unique names).
        drop(srv);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let fake2 = Fake::new();
        let srv2 = serve(&bus.address, &fake2, &BOTH).await;
        let iface2 = srv2
            .object_server()
            .interface::<_, Fake>("/org/gorca/ShellHelper")
            .await
            .unwrap();
        let before = seen.load(Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(9), async {
            loop {
                Fake::clipboard_owner_changed(iface2.signal_emitter())
                    .await
                    .unwrap();
                if seen.load(Ordering::SeqCst) > before {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the renewed watch binds the new helper owner");
        task.abort();
        let _ = task.await;
    }

    /// Real helper v4 in a private headless GNOME Shell (`tests/clipboard/run_private.sh`): the
    /// daemon sink round-trips UTF-8, maps the real `locked:` refusal, receives owner changes
    /// from another client's write (and stops after cancellation), measures the 10k-character
    /// virtual-copy write (W6) and leaves the secret canary out of the helper journal (CH4).
    /// Ignored by default; skips loudly unless the private rig asks for it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "private headless GNOME Shell clipboard rig: tests/clipboard/run_private.sh"]
    async fn private_shell_sink_roundtrip_latency_owner_watch_and_canary() {
        if std::env::var("GORCA_S9B_PRIVATE_RIG").ok().as_deref() != Some("1") {
            eprintln!("SKIPPED: GORCA_S9B_PRIVATE_RIG is not set");
            return;
        }
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").expect("private session bus");
        assert!(
            address.contains("/gorca-h."),
            "refusing to run outside the private session: {address}"
        );
        let workdir = std::env::var("GORCA_S9B_RIG_WORKDIR").expect("rig workdir");
        let log_path = std::path::Path::new(&workdir).join("shell.log");
        let conn = connect(&address).await;
        let opts = Options {
            session_address: Some(address.clone()),
            ..Options::default()
        };
        let sink = build_sink(&opts)
            .await
            .expect("the daemon wiring builds the clipboard sink on the private bus");

        // Round trip ASCII, Cyrillic, astral and the secret canary through the sink.
        for text in ["hello gorca я😀", "", CANARY] {
            sink.set_text(1, ClipText::new(text).unwrap(), dl(500))
                .await
                .unwrap();
            let got = sink.get_text(2, dl(500)).await.unwrap();
            assert_eq!(got.as_str(), text, "round trip");
        }

        // The locked private Shell refuses both directions with a typed Locked error.
        test_probe(&conn, "Lock").await.unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            sink.set_text(3, ClipText::new("locked").unwrap(), dl(500))
                .await
                .unwrap_err(),
            ClipError::Locked
        );
        assert_eq!(
            sink.get_text(4, dl(500)).await.unwrap_err(),
            ClipError::Locked
        );
        test_probe(&conn, "Unlock").await.unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        sink.set_text(5, ClipText::new("after-unlock").unwrap(), dl(500))
            .await
            .unwrap();
        assert_eq!(
            sink.get_text(6, dl(500)).await.unwrap().as_str(),
            "after-unlock"
        );

        // Another client's direct St.Clipboard write makes the helper emit ClipboardOwnerChanged.
        let seen = Arc::new(AtomicU64::new(0));
        let notified = Arc::clone(&seen);
        let watch = tokio::spawn(sink.watch_owner(Arc::new(move || {
            notified.fetch_add(1, Ordering::SeqCst);
        })));
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                gorca_dbus::call_method(
                    &conn,
                    dl(1000),
                    "org.gorca.TestProbe",
                    "/org/gorca/TestProbe",
                    "org.gorca.TestProbe",
                    "SetClipboardText",
                    &("probe-write",),
                )
                .await
                .unwrap();
                if seen.load(Ordering::SeqCst) >= 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("owner-change signal reaches the sink");
        watch.abort();
        let _ = watch.await;
        let frozen = seen.load(Ordering::SeqCst);
        gorca_dbus::call_method(
            &conn,
            dl(1000),
            "org.gorca.TestProbe",
            "/org/gorca/TestProbe",
            "org.gorca.TestProbe",
            "SetClipboardText",
            &("after-cancel",),
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            seen.load(Ordering::SeqCst),
            frozen,
            "a cancelled owner watch stays cancelled"
        );

        // W6 proxy at the sink boundary: 10k-character virtual copy write wall time.
        let text10k = "abcdefghij".repeat(1000);
        let trials = 40_usize;
        let mut samples = Vec::with_capacity(trials);
        for i in 0..trials {
            let t0 = Instant::now();
            sink.set_text(
                100 + i as u64,
                ClipText::new(text10k.clone()).unwrap(),
                dl(500),
            )
            .await
            .unwrap();
            samples.push(t0.elapsed());
            let got = sink.get_text(1000 + i as u64, dl(500)).await.unwrap();
            assert_eq!(got.as_str(), text10k, "10k readback trial {i}");
        }
        samples.sort_unstable();
        let p50 = samples[samples.len() / 2];
        let p99 = samples[(samples.len() * 99 / 100).min(samples.len() - 1)];
        let max = samples[samples.len() - 1];
        println!(
            "M15|S9B|W6|PASS_IF_P99_LE_50MS|chars=10000 trials={trials} p50_us={} p99_us={} max_us={} ceiling_ms=50",
            p50.as_micros(),
            p99.as_micros(),
            max.as_micros()
        );
        assert!(
            p99 <= Duration::from_millis(50),
            "10k virtual copy p99 {p99:?} exceeds 50 ms (p50 {p50:?}, max {max:?})"
        );

        // CH4: the helper journal never contains clipboard text.
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            !log.contains(CANARY),
            "canary leaked into the helper journal"
        );
        assert!(
            !log.contains("abcdefghijabcdefghij"),
            "10k payload leaked into the helper journal"
        );
        println!(
            "M15|S9B|CH4|PASS|canary_in_shell_log=0 payload_in_shell_log=0 log_bytes={}",
            log.len()
        );
    }

    #[test]
    fn wiring_is_off_in_shadow_mode_and_installs_before_any_core_clone() {
        // The decision is pure: shadow is read-only, so no sink is built.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let shadow = Options {
                shadow: true,
                ..Options::default()
            };
            assert!(build_sink(&shadow).await.is_none());
            let no_bus = Options {
                session_address: None,
                ..Options::default()
            };
            assert!(build_sink(&no_bus).await.is_none());
            let bad = Options {
                session_address: Some("unix:path=/nonexistent/gorca-clipboard-bus".to_owned()),
                ..Options::default()
            };
            assert!(build_sink(&bad).await.is_none());
            // Safe mode still installs the sink when the bus can be reached; its availability
            // depends only on the helper (requests answer Unavailable without it).
            let Some(bus) = Bus::start() else {
                eprintln!("skipped: dbus-daemon unavailable");
                return;
            };
            let safe = Options {
                session_address: Some(bus.address.clone()),
                safe_mode: true,
                ..Options::default()
            };
            let sink = build_sink(&safe).await;
            assert!(sink.is_some(), "safe mode wires the clipboard sink");
            // Installing on a fresh core succeeds (the shared state was not cloned yet).
            let core = Core::new(gorca_core::CoreConfig::default());
            let _core = wire_clipboard(core, &safe).await;
        });
    }
}
