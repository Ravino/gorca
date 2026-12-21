// SPDX-License-Identifier: GPL-3.0-or-later
//! Daemon-side braille service (ADR-0009 sections 3.2, 6.1, 6.5 and 8.2).
//!
//! [`BrailleService`] implements `gorca_output_api::BrailleOut`: `show`/`configure`/`control`
//! only enqueue into a bounded latest-wins mailbox and return at once, and `link` is one atomic
//! snapshot load. [`BrailleDriver::run`] owns the helper process, protocol deadlines, reconnect
//! grace timers and event forwarding. It never awaits anything without a deadline.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use gorca_braille::keys::{BrailleControl, BrailleKey};
use gorca_braille::present::{CellRoute, PresentId};
use gorca_braille::proto::{ClientMsg, HelperMsg, HelperNotice, PROTO_VERSION};
use gorca_braille::state::{LinkWire, UnavailableReason};
use gorca_braille::{BrailleConfig, BraillePresentation};
use gorca_output_api::{BrailleLink, BrailleNotice, BrailleOut};
use gorca_rt::{CancellationToken, mpsc};
use tokio::sync::Notify;

use crate::client::{ClientEvent, EVENT_QUEUE, HelperConnection};
use crate::watchdog::{
    HEALTHY_RESET, LOSS_GRACE, PING_INTERVAL, SHOWN_DEADLINE, Watchdog, restart_backoff_ms,
};

/// Bounded service mailbox capacity (ADR-0009 section 6.5).
pub const MAILBOX_CAP: usize = 64;
/// Deadline for one write to the helper's stdin pipe.
const WRITE_DEADLINE: Duration = Duration::from_millis(100);

/// Non-blocking event sink from the service to the daemon (input lane and Reader inbox).
/// Returning `false` means the bounded destination queue was full and the event was dropped.
pub trait BrailleEventSink: Send + Sync + 'static {
    fn key(&self, key: BrailleKey, driver: Option<Arc<str>>) -> bool;
    fn route(&self, present: PresentId, hit: CellRoute) -> bool;
    fn link(&self, link: BrailleLink) -> bool;
    fn notice(&self, notice: BrailleNotice) -> bool;
}

/// Discards every event (tests and disabled wiring).
#[derive(Debug, Default)]
pub struct NullBrailleSink;

impl BrailleEventSink for NullBrailleSink {
    fn key(&self, _key: BrailleKey, _driver: Option<Arc<str>>) -> bool {
        true
    }
    fn route(&self, _present: PresentId, _hit: CellRoute) -> bool {
        true
    }
    fn link(&self, _link: BrailleLink) -> bool {
        true
    }
    fn notice(&self, _notice: BrailleNotice) -> bool {
        true
    }
}

/// Service counters (cheap atomic snapshot).
#[derive(Debug, Default)]
pub struct ServiceStats {
    pub(crate) shows_dropped: AtomicU64,
    pub(crate) frames_coalesced: AtomicU64,
    pub(crate) key_dropped: AtomicU64,
    pub(crate) route_dropped: AtomicU64,
    pub(crate) msg_dropped: AtomicU64,
    pub(crate) helper_stall: AtomicU64,
    pub(crate) restarts: AtomicU64,
    pub(crate) spawn_failed: AtomicU64,
    pub(crate) protocol_errors: AtomicU64,
    pub(crate) controls_dropped: AtomicU64,
}

/// Snapshot of [`ServiceStats`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ServiceCounters {
    pub shows_dropped: u64,
    pub frames_coalesced: u64,
    pub key_dropped: u64,
    pub route_dropped: u64,
    pub msg_dropped: u64,
    pub helper_stall: u64,
    pub restarts: u64,
    pub spawn_failed: u64,
    pub protocol_errors: u64,
    pub controls_dropped: u64,
}

impl ServiceStats {
    pub(crate) fn snapshot(&self) -> ServiceCounters {
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        ServiceCounters {
            shows_dropped: get(&self.shows_dropped),
            frames_coalesced: get(&self.frames_coalesced),
            key_dropped: get(&self.key_dropped),
            route_dropped: get(&self.route_dropped),
            msg_dropped: get(&self.msg_dropped),
            helper_stall: get(&self.helper_stall),
            restarts: get(&self.restarts),
            spawn_failed: get(&self.spawn_failed),
            protocol_errors: get(&self.protocol_errors),
            controls_dropped: get(&self.controls_dropped),
        }
    }
}

#[derive(Clone)]
enum ServiceCmd {
    Show(Arc<BraillePresentation>),
    Configure(Arc<BrailleConfig>),
    Control(BrailleControl),
}

#[derive(Default)]
struct MailboxState {
    queue: VecDeque<ServiceCmd>,
}

struct Mailbox {
    state: Mutex<MailboxState>,
    notify: Notify,
    stats: Arc<ServiceStats>,
}

impl Mailbox {
    fn new(stats: Arc<ServiceStats>) -> Mailbox {
        Mailbox {
            state: Mutex::new(MailboxState::default()),
            notify: Notify::new(),
            stats,
        }
    }

    /// Make room for a non-Configure command without ever evicting the coalesced Configure slot
    /// (SF-8): drop the oldest Show first, then the oldest Control. Returns false only when the
    /// queue holds nothing evictable (a lone Configure).
    fn evict_for_command(&self, st: &mut MailboxState) -> bool {
        if let Some(pos) = st
            .queue
            .iter()
            .position(|c| matches!(c, ServiceCmd::Show(_)))
        {
            st.queue.remove(pos);
            self.stats.shows_dropped.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        if let Some(pos) = st
            .queue
            .iter()
            .position(|c| matches!(c, ServiceCmd::Control(_)))
        {
            st.queue.remove(pos);
            self.stats.controls_dropped.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        false
    }

    fn push_show(&self, presentation: Arc<BraillePresentation>) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if st.queue.len() >= MAILBOX_CAP && !self.evict_for_command(&mut st) {
            // Only a reserved Configure is queued; keep it and drop the incoming frame.
            self.stats.shows_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        st.queue.push_back(ServiceCmd::Show(presentation));
        drop(st);
        self.notify.notify_one();
    }

    fn push_configure(&self, config: Arc<BrailleConfig>) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // Latest configuration wins: replace an already queued Configure.
        if let Some(slot) = st
            .queue
            .iter_mut()
            .find(|c| matches!(c, ServiceCmd::Configure(_)))
        {
            *slot = ServiceCmd::Configure(config);
            drop(st);
            self.notify.notify_one();
            return;
        }
        if st.queue.len() >= MAILBOX_CAP && !self.evict_for_command(&mut st) {
            self.stats.controls_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        st.queue.push_back(ServiceCmd::Configure(config));
        drop(st);
        self.notify.notify_one();
    }

    fn push_control(&self, cmd: BrailleControl) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if st.queue.len() >= MAILBOX_CAP {
            // Pan is movement and kept; a refresh can be dropped when the mailbox is full.
            if matches!(cmd, BrailleControl::Refresh) {
                self.stats.controls_dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            if !self.evict_for_command(&mut st) {
                // Only the reserved Configure is queued: drop the incoming control.
                self.stats.controls_dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        st.queue.push_back(ServiceCmd::Control(cmd));
        drop(st);
        self.notify.notify_one();
    }

    fn drain(&self) -> Vec<ServiceCmd> {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.queue.drain(..).collect()
    }

    fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

/// The daemon-side braille output handle. Cheap to clone through `Arc`.
pub struct BrailleService {
    mailbox: Arc<Mailbox>,
    link: Arc<ArcSwap<BrailleLink>>,
    stats: Arc<ServiceStats>,
    sink: Arc<dyn BrailleEventSink>,
    helper_path: Option<PathBuf>,
}

impl BrailleService {
    /// Create the output handle and the driver future to run (owned by the daemon's task set).
    pub fn new(
        helper_path: Option<PathBuf>,
        sink: Arc<dyn BrailleEventSink>,
    ) -> (Arc<BrailleService>, BrailleDriver) {
        let stats = Arc::new(ServiceStats::default());
        let mailbox = Arc::new(Mailbox::new(Arc::clone(&stats)));
        let link = Arc::new(ArcSwap::from_pointee(BrailleLink::Disabled));
        let service = Arc::new(BrailleService {
            mailbox: Arc::clone(&mailbox),
            link: Arc::clone(&link),
            stats: Arc::clone(&stats),
            sink,
            helper_path,
        });
        let driver = BrailleDriver {
            service: Arc::clone(&service),
            mailbox,
            link,
            stats,
            watchdog: Watchdog::new(),
            events_tx: None,
            events_rx: None,
            helper: None,
            generation: 0,
            config: None,
            last_presentation: None,
            outstanding_show: None,
            pending_show: None,
            link_state: BrailleLink::Disabled,
            ready: false,
            enabled: false,
            restart_at: None,
            restart_attempt: 0,
            healthy_since: None,
            loss_deadline: None,
            loss_pending: false,
            loss_notice_sent: false,
            unavailable_sent: false,
            ever_ready: false,
            fatal_unavailable: false,
        };
        (service, driver)
    }

    /// Service counter snapshot.
    #[must_use]
    pub fn counters(&self) -> ServiceCounters {
        self.stats.snapshot()
    }

    /// The recorded helper path (diagnostics).
    #[must_use]
    pub fn helper_path(&self) -> Option<&std::path::Path> {
        self.helper_path.as_deref()
    }
}

impl std::fmt::Debug for BrailleService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrailleService")
            .field("link", &self.link())
            .field("helpers", &self.helper_path)
            .finish_non_exhaustive()
    }
}

impl BrailleOut for BrailleService {
    fn show(&self, presentation: Arc<BraillePresentation>) {
        self.mailbox.push_show(presentation);
    }

    fn configure(&self, config: Arc<BrailleConfig>) {
        self.mailbox.push_configure(config);
    }

    fn control(&self, cmd: BrailleControl) {
        self.mailbox.push_control(cmd);
    }

    fn link(&self) -> BrailleLink {
        (**self.link.load()).clone()
    }
}

/// The service's helper-supervision task. Owned by the daemon task set; stops the recorded
/// helper child on shutdown.
#[allow(clippy::struct_excessive_bools)] // independent supervision and grace-pending flags
pub struct BrailleDriver {
    service: Arc<BrailleService>,
    mailbox: Arc<Mailbox>,
    link: Arc<ArcSwap<BrailleLink>>,
    stats: Arc<ServiceStats>,
    watchdog: Watchdog,
    /// Reconstituted once; reader tasks clone the sender with their generation.
    events_tx: Option<mpsc::Sender<(u64, ClientEvent)>>,
    events_rx: Option<mpsc::Receiver<(u64, ClientEvent)>>,
    helper: Option<HelperConnection>,
    generation: u64,
    config: Option<Arc<BrailleConfig>>,
    last_presentation: Option<Arc<BraillePresentation>>,
    outstanding_show: Option<PresentId>,
    pending_show: Option<Arc<BraillePresentation>>,
    link_state: BrailleLink,
    ready: bool,
    enabled: bool,
    restart_at: Option<Instant>,
    restart_attempt: u8,
    healthy_since: Option<Instant>,
    loss_deadline: Option<Instant>,
    loss_pending: bool,
    loss_notice_sent: bool,
    unavailable_sent: bool,
    ever_ready: bool,
    fatal_unavailable: bool,
}

impl std::fmt::Debug for BrailleDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrailleDriver")
            .field("link", &self.link_state)
            .field("ready", &self.ready)
            .field("enabled", &self.enabled)
            .field(
                "helper_pid",
                &self.helper.as_ref().and_then(HelperConnection::pid),
            )
            .finish_non_exhaustive()
    }
}

enum Wake {
    Mailbox,
    Event(Option<(u64, ClientEvent)>),
    Timer,
}

impl BrailleDriver {
    /// Run until `shutdown` is cancelled, stopping the helper child gracefully.
    pub async fn run(mut self, shutdown: CancellationToken) {
        let (tx, rx) = mpsc::channel::<(u64, ClientEvent)>(EVENT_QUEUE);
        self.events_tx = Some(tx);
        self.events_rx = Some(rx);
        let mailbox = Arc::clone(&self.mailbox);
        loop {
            let now = Instant::now();
            let next = self.next_timer(now);
            let wake = {
                let notified = mailbox.notified();
                tokio::pin!(notified);
                let rx = self.events_rx.as_mut();
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    () = &mut notified => Wake::Mailbox,
                    ev = async {
                        match rx {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    } => Wake::Event(ev),
                    () = sleep_until_opt(next) => Wake::Timer,
                }
            };
            match wake {
                Wake::Mailbox => {
                    let cmds = self.mailbox.drain();
                    for cmd in cmds {
                        self.handle_cmd(cmd, Instant::now()).await;
                    }
                }
                Wake::Event(Some((generation, event))) => {
                    self.handle_client_event(generation, event).await;
                }
                Wake::Event(None) | Wake::Timer => {}
            }
            self.on_timer(Instant::now()).await;
        }
        self.stop_helper().await;
        self.set_link(&BrailleLink::Disabled, Instant::now());
    }

    fn next_timer(&self, now: Instant) -> Option<Instant> {
        let mut next = self.watchdog.next_deadline();
        if let Some(at) = self.restart_at {
            next = Some(next.map_or(at, |n| n.min(at)));
        }
        if let Some(at) = self.loss_deadline {
            next = Some(next.map_or(at, |n| n.min(at)));
        }
        // The watchdog's next ping is scheduled only after Hello; if it is due now, wake at now.
        if self.ready && self.watchdog.ping_due(now) {
            next = Some(now);
        }
        if let Some(since) = self.healthy_since
            && self.restart_attempt > 0
            && now >= since + HEALTHY_RESET
        {
            // Backoff reset is handled in on_timer; wake then.
            let at = since + HEALTHY_RESET;
            next = Some(next.map_or(at, |n| n.min(at)));
        }
        next
    }

    async fn on_timer(&mut self, now: Instant) {
        if self.ready
            && let Some(since) = self.healthy_since
            && now >= since + HEALTHY_RESET
        {
            self.restart_attempt = 0;
            self.healthy_since = None;
        }
        if self.restart_at.is_some_and(|at| now >= at)
            && self.enabled
            && !self.fatal_unavailable
            && self.helper.is_none()
        {
            self.restart_at = None;
            self.spawn_helper(now).await;
        }
        if self.loss_deadline.is_some_and(|at| now >= at) {
            self.loss_deadline = None;
            if self.loss_pending && !self.ready {
                self.loss_pending = false;
                if !self.loss_notice_sent && self.enabled {
                    self.loss_notice_sent = true;
                    self.emit_notice(BrailleNotice::DisplayLost);
                }
            }
        }
        if let Some(miss) = self.watchdog.poll(now) {
            self.stats.helper_stall.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(?miss, "braille helper missed a deadline; restarting it");
            self.fail_helper(now).await;
            return;
        }
        if self.watchdog.ping_due(now) && self.helper.is_some() {
            self.watchdog.on_ping_sent(now);
            let sent = self.send_msg(&ClientMsg::Ping).await;
            if !sent {
                self.fail_helper(now).await;
            }
        }
    }

    async fn handle_cmd(&mut self, cmd: ServiceCmd, now: Instant) {
        match cmd {
            ServiceCmd::Show(presentation) => self.handle_show(presentation, now).await,
            ServiceCmd::Configure(config) => self.handle_configure(config, now).await,
            ServiceCmd::Control(control) => self.handle_control(control, now).await,
        }
    }

    async fn handle_show(&mut self, presentation: Arc<BraillePresentation>, now: Instant) {
        self.last_presentation = Some(Arc::clone(&presentation));
        if !self.enabled || self.helper.is_none() || !self.ready {
            return;
        }
        if self.outstanding_show.is_some() {
            if self.pending_show.is_some() {
                self.stats.frames_coalesced.fetch_add(1, Ordering::Relaxed);
            }
            self.pending_show = Some(presentation);
            return;
        }
        self.send_show(presentation, now).await;
    }

    async fn send_show(&mut self, presentation: Arc<BraillePresentation>, now: Instant) {
        let id = presentation.id;
        let msg = ClientMsg::Show {
            presentation: (*presentation).clone(),
        };
        if !self.send_msg(&msg).await {
            self.fail_helper(now).await;
            return;
        }
        self.outstanding_show = Some(id);
        self.watchdog.on_show_sent(id, true, now);
    }

    async fn handle_configure(&mut self, config: Arc<BrailleConfig>, now: Instant) {
        let enabled = config.enabled;
        self.config = Some(config);
        self.enabled = enabled;
        if !enabled {
            self.fatal_unavailable = false;
            self.stop_helper().await;
            self.restart_at = None;
            self.loss_deadline = None;
            self.loss_pending = false;
            self.loss_notice_sent = false;
            self.unavailable_sent = false;
            self.ever_ready = false;
            self.healthy_since = None;
            self.set_link(&BrailleLink::Disabled, now);
            return;
        }
        if self.fatal_unavailable {
            return;
        }
        if let Some(cfg) = self.config.clone() {
            if self.helper.is_some() {
                let msg = ClientMsg::Configure {
                    config: (*cfg).clone(),
                };
                if !self.send_msg(&msg).await {
                    self.fail_helper(now).await;
                }
            } else if self
                .service
                .helper_path
                .as_ref()
                .is_none_or(|p| !p.is_file())
            {
                self.enter_unavailable(now);
            } else if self.restart_at.is_none() {
                self.spawn_helper(now).await;
            }
        }
    }

    async fn handle_control(&mut self, cmd: BrailleControl, now: Instant) {
        if !self.enabled || self.fatal_unavailable {
            return;
        }
        if matches!(cmd, BrailleControl::Refresh)
            && self.restart_at.is_some()
            && self.helper.is_none()
        {
            self.restart_at = Some(now);
        }
        if self.helper.is_none() {
            if matches!(cmd, BrailleControl::Refresh) && self.restart_at.is_none() {
                self.spawn_helper(now).await;
            }
            return;
        }
        let msg = ClientMsg::Control { cmd };
        if !self.send_msg(&msg).await {
            self.fail_helper(now).await;
        }
    }

    async fn handle_client_event(&mut self, generation: u64, event: ClientEvent) {
        if generation != self.generation || self.helper.is_none() {
            return;
        }
        let now = Instant::now();
        match event {
            ClientEvent::Closed => {
                tracing::warn!("braille helper closed its output; restarting it");
                self.fail_helper(now).await;
            }
            ClientEvent::Protocol(message) => {
                self.stats.protocol_errors.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(%message, "braille helper protocol error; restarting it");
                self.fail_helper(now).await;
            }
            ClientEvent::Msg(msg) => self.handle_helper_msg(msg, now).await,
        }
    }

    async fn handle_helper_msg(&mut self, msg: HelperMsg, now: Instant) {
        match msg {
            HelperMsg::Hello { version, .. } => {
                if version != PROTO_VERSION {
                    self.stats.protocol_errors.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(
                        version,
                        "braille helper protocol version mismatch; braille unavailable"
                    );
                    self.fatal_unavailable = true;
                    self.stop_helper().await;
                    self.set_link(&BrailleLink::Unavailable, now);
                    return;
                }
                self.watchdog.on_hello(now);
                if let Some(cfg) = self.config.clone() {
                    let msg = ClientMsg::Configure {
                        config: (*cfg).clone(),
                    };
                    if !self.send_msg(&msg).await {
                        self.fail_helper(now).await;
                    }
                }
            }
            HelperMsg::State { link } => self.handle_link_wire(link, now).await,
            HelperMsg::Key { key, driver, .. } => {
                if !self.service.sink.key(key, driver) {
                    self.stats.key_dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            HelperMsg::Route { present, hit, .. } => {
                if !self.service.sink.route(present, hit) {
                    self.stats.route_dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            HelperMsg::Shown { id, .. } => {
                if self.watchdog.on_shown(id) {
                    self.outstanding_show = None;
                    if let Some(next) = self.pending_show.take() {
                        self.send_show(next, now).await;
                    }
                }
            }
            HelperMsg::Notice { notice } => self.handle_notice(notice, now),
            HelperMsg::Pong => self.watchdog.on_pong(),
            HelperMsg::Error { code, message } => {
                tracing::warn!(code, %message, "braille helper reported an error");
            }
        }
    }

    async fn handle_link_wire(&mut self, wire: LinkWire, now: Instant) {
        let next = match wire {
            LinkWire::Disabled => BrailleLink::Disabled,
            LinkWire::Unavailable(_) => BrailleLink::Unavailable,
            LinkWire::Disconnected { .. } | LinkWire::Connecting => BrailleLink::Waiting,
            LinkWire::Ready(info) => BrailleLink::Ready(Arc::new(info)),
            LinkWire::Lost { .. } => BrailleLink::Lost,
        };
        let was_ready = self.ready;
        self.ready = matches!(next, BrailleLink::Ready(_));
        if !self.ready {
            self.outstanding_show = None;
            self.pending_show = None;
            self.watchdog.on_show_sent(PresentId(0), false, now);
        }
        self.set_link(&next, now);
        if self.ready && !was_ready {
            self.healthy_since = Some(now);
            if let Some(p) = self.last_presentation.clone() {
                self.outstanding_show = None;
                self.pending_show = None;
                self.send_show(p, now).await;
            }
        }
    }

    fn handle_notice(&mut self, notice: HelperNotice, _now: Instant) {
        match notice {
            HelperNotice::TableFallback {
                requested,
                fallback,
            } => {
                self.emit_notice(BrailleNotice::TableFallback {
                    requested,
                    fallback,
                });
            }
            HelperNotice::Unavailable { reason } => {
                if self.ever_ready && !self.unavailable_sent {
                    self.unavailable_sent = true;
                    self.emit_notice(BrailleNotice::Unavailable);
                }
                tracing::warn!(?reason, "braille helper reported unavailable");
            }
            HelperNotice::DisplayLost => {
                if !self.loss_notice_sent {
                    self.loss_notice_sent = true;
                    self.emit_notice(BrailleNotice::DisplayLost);
                }
            }
            HelperNotice::DisplayConnected => {
                if self.loss_notice_sent {
                    self.loss_notice_sent = false;
                    self.emit_notice(BrailleNotice::DisplayConnected);
                }
            }
        }
    }

    fn set_link(&mut self, next: &BrailleLink, now: Instant) {
        if *next == self.link_state {
            return;
        }
        let prev = std::mem::replace(&mut self.link_state, next.clone());
        self.link.store(Arc::new(next.clone()));
        if !self.service.sink.link(next.clone()) {
            self.stats.msg_dropped.fetch_add(1, Ordering::Relaxed);
        }
        let was_ready = matches!(prev, BrailleLink::Ready(_));
        match next {
            BrailleLink::Ready(_) => {
                self.ever_ready = true;
                self.unavailable_sent = false;
                self.loss_deadline = None;
                self.loss_pending = false;
                if self.loss_notice_sent {
                    self.loss_notice_sent = false;
                    self.emit_notice(BrailleNotice::DisplayConnected);
                }
                if self.healthy_since.is_none() {
                    self.healthy_since = Some(now);
                }
            }
            BrailleLink::Lost | BrailleLink::Waiting => {
                if was_ready {
                    self.arm_loss(now);
                }
            }
            BrailleLink::Unavailable => {
                self.loss_deadline = None;
                self.loss_pending = false;
            }
            BrailleLink::Disabled => {
                self.loss_deadline = None;
                self.loss_pending = false;
                self.loss_notice_sent = false;
                self.healthy_since = None;
                self.ever_ready = false;
                self.unavailable_sent = false;
            }
        }
    }

    fn arm_loss(&mut self, now: Instant) {
        if self.loss_deadline.is_none() {
            self.loss_deadline = Some(now + LOSS_GRACE);
            self.loss_pending = true;
        }
    }

    fn emit_notice(&mut self, notice: BrailleNotice) {
        if !self.service.sink.notice(notice) {
            self.stats.msg_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn enter_unavailable(&mut self, now: Instant) {
        self.restart_at = None;
        self.set_link(&BrailleLink::Unavailable, now);
    }

    async fn spawn_helper(&mut self, now: Instant) {
        if !self.enabled || self.fatal_unavailable || self.helper.is_some() {
            return;
        }
        let Some(path) = self.service.helper_path.clone() else {
            self.enter_unavailable(now);
            return;
        };
        if !path.is_file() {
            self.enter_unavailable(now);
            return;
        }
        let Some(events) = self.events_tx.clone() else {
            return;
        };
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        match HelperConnection::spawn(&path, generation, events, Arc::clone(&self.stats)) {
            Ok(conn) => {
                self.stats.restarts.fetch_add(1, Ordering::Relaxed);
                self.helper = Some(conn);
                self.watchdog.on_spawn(now);
                self.restart_at = None;
                self.set_link(&BrailleLink::Waiting, now);
                let hello = ClientMsg::Hello {
                    version: PROTO_VERSION,
                };
                if !self.send_msg(&hello).await {
                    self.fail_helper(now).await;
                }
            }
            Err(e) => {
                self.stats.spawn_failed.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(error = %e, path = %path.display(), "cannot spawn braille helper");
                self.enter_unavailable(now);
            }
        }
    }

    async fn send_msg(&mut self, msg: &ClientMsg) -> bool {
        let Some(conn) = self.helper.as_mut() else {
            return false;
        };
        match tokio::time::timeout(WRITE_DEADLINE, conn.send(msg)).await {
            Ok(Ok(())) => true,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "write to braille helper failed");
                false
            }
            Err(_) => {
                tracing::warn!("write to braille helper timed out");
                false
            }
        }
    }

    async fn fail_helper(&mut self, now: Instant) {
        self.stop_helper().await;
        self.ready = false;
        self.outstanding_show = None;
        self.pending_show = None;
        if self.enabled && !self.fatal_unavailable {
            let attempt = self.restart_attempt.saturating_add(1);
            self.restart_attempt = attempt;
            let delay = Duration::from_millis(restart_backoff_ms(attempt));
            self.restart_at = Some(now + delay);
            self.set_link(&BrailleLink::Waiting, now);
        }
    }

    async fn stop_helper(&mut self) {
        self.watchdog.on_stop();
        if let Some(conn) = self.helper.take() {
            conn.stop().await;
        }
    }
}

async fn sleep_until_opt(at: Option<Instant>) {
    match at {
        Some(at) => {
            tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await;
        }
        None => std::future::pending::<()>().await,
    }
}

/// Map a wire link to the public link snapshot (used by tests).
#[must_use]
pub fn wire_to_link(wire: &LinkWire) -> BrailleLink {
    match wire {
        LinkWire::Disabled => BrailleLink::Disabled,
        LinkWire::Unavailable(_) => BrailleLink::Unavailable,
        LinkWire::Disconnected { .. } | LinkWire::Connecting => BrailleLink::Waiting,
        LinkWire::Ready(info) => BrailleLink::Ready(Arc::new(info.clone())),
        LinkWire::Lost { .. } => BrailleLink::Lost,
    }
}

/// Reason helper for tests: the service default link state.
#[must_use]
pub fn default_link() -> BrailleLink {
    BrailleLink::Disabled
}

/// Keep the constant visible to docs/tests.
#[must_use]
pub const fn ping_interval() -> Duration {
    PING_INTERVAL
}

/// Keep the constant visible to docs/tests.
#[must_use]
pub const fn shown_deadline() -> Duration {
    SHOWN_DEADLINE
}

/// Keep the constant visible to docs/tests.
#[must_use]
pub fn unavailable_reason_code(reason: UnavailableReason) -> u8 {
    reason.code()
}

#[must_use]
pub fn loss_grace() -> Duration {
    LOSS_GRACE
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use gorca_braille::BrailleConfig;
    use gorca_braille::keys::BrailleKey;
    use gorca_braille::present::{Anchor, BraillePresentation, LangTag, PresentKind, Region};
    use gorca_rt::CancellationToken;

    use super::*;

    static NEXT_TMP: AtomicU64 = AtomicU64::new(1);

    struct TempScript {
        dir: PathBuf,
        path: PathBuf,
        pid_file: PathBuf,
    }

    impl Drop for TempScript {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn script(extra_on_hello: &str, hang_on_eof: bool) -> TempScript {
        let n = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("gorca-brlapi-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("helper.pid");
        let eof = if hang_on_eof {
            "        time.sleep(1)\n        continue"
        } else {
            "        break"
        };
        let path = dir.join("helper.py");
        let body = format!(
            r"#!/usr/bin/python3
import os, struct, sys, time
def s(x):
    b = x.encode()
    return struct.pack('<H', len(b)) + b
def send(tag, payload):
    sys.stdout.buffer.write(struct.pack('<I', len(payload)) + bytes([tag]) + payload)
    sys.stdout.buffer.flush()
def hello():
    send(0x81, struct.pack('<H', 1) + b'\x00\x00')
def state_ready():
    send(0x82, struct.pack('<BHHB', 4, 40, 1, 8) + s('vr') + s('Virtual'))
def shown(pid):
    send(0x85, struct.pack('<QQI', pid, 0, 40))
def key(name):
    send(0x83, s(name) + b'\x00' + struct.pack('<Q', 0))
def route(present):
    node = struct.pack('<HIQ', 1, 1, 5)
    pay = struct.pack('<Q', present) + b'\x01' + node + struct.pack('<I', 2) + struct.pack('<Q', 0)
    send(0x84, pay)
def notice(code):
    send(0x86, bytes([code]))
open({pidfile:?}, 'w').write(str(os.getpid()))
while True:
    hdr = sys.stdin.buffer.read(4)
    if len(hdr) < 4:
{eof}
    n = struct.unpack('<I', hdr)[0]
    tag = sys.stdin.buffer.read(1)
    if len(tag) < 1:
        break
    payload = sys.stdin.buffer.read(n) if n else b''
    if len(payload) < n:
        break
    t = tag[0]
    if t == 1:
        hello()
        state_ready()
        {extra}
    elif t == 3:
        shown(struct.unpack('<Q', payload[:8])[0])
    elif t == 5:
        send(0x87, b'')
",
            pidfile = pid_file.display().to_string(),
            extra = extra_on_hello,
        );
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        TempScript {
            dir,
            path,
            pid_file,
        }
    }

    #[derive(Default)]
    struct RecSink {
        keys: Mutex<Vec<BrailleKey>>,
        routes: Mutex<Vec<(PresentId, CellRoute)>>,
        links: Mutex<Vec<BrailleLink>>,
        notices: Mutex<Vec<BrailleNotice>>,
    }

    impl BrailleEventSink for RecSink {
        fn key(&self, key: BrailleKey, _driver: Option<Arc<str>>) -> bool {
            self.keys.lock().unwrap().push(key);
            true
        }
        fn route(&self, present: PresentId, hit: CellRoute) -> bool {
            self.routes.lock().unwrap().push((present, hit));
            true
        }
        fn link(&self, link: BrailleLink) -> bool {
            self.links.lock().unwrap().push(link);
            true
        }
        fn notice(&self, notice: BrailleNotice) -> bool {
            self.notices.lock().unwrap().push(notice);
            true
        }
    }

    fn presentation(id: u64) -> Arc<BraillePresentation> {
        let p = BraillePresentation::new(
            PresentId(id),
            gorca_model::Epoch(0),
            PresentKind::Focus,
            LangTag::from_tag("en"),
            [Region::new(Arc::from("hello"))],
        )
        .with_cursor(Anchor {
            region: 0,
            offset: 1,
        });
        Arc::new(p)
    }

    async fn wait_until(mut cond: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !cond() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("condition within timeout");
    }

    #[test]
    fn mailbox_is_bounded_latest_wins_coalesces_and_counts() {
        let (service, _driver) = BrailleService::new(None, Arc::new(NullBrailleSink));
        for id in 0..(MAILBOX_CAP as u64 + 6) {
            service.show(presentation(id));
        }
        assert_eq!(service.counters().shows_dropped, 6);
        service.configure(Arc::new(BrailleConfig {
            enabled: true,
            ..Default::default()
        }));
        assert_eq!(service.counters().shows_dropped, 7);
        service.configure(Arc::new(BrailleConfig {
            enabled: false,
            ..Default::default()
        }));
        assert_eq!(service.counters().shows_dropped, 7);
        let drained = service.mailbox.drain();
        assert_eq!(
            drained
                .iter()
                .filter(|c| matches!(c, ServiceCmd::Configure(_)))
                .count(),
            1
        );
        assert!(matches!(
            drained.last(),
            Some(ServiceCmd::Configure(cfg)) if !cfg.enabled
        ));
        for _ in 0..MAILBOX_CAP {
            service.show(presentation(1));
        }
        service.control(BrailleControl::Refresh);
        assert_eq!(service.counters().controls_dropped, 1);
        service.control(BrailleControl::Pan {
            dir: gorca_braille::PanDir::Left,
            step: gorca_braille::PanStep::Cell,
        });
        assert_eq!(service.counters().shows_dropped, 8);
    }

    #[test]
    fn configure_survives_mailbox_saturation_from_controls_and_shows() {
        let (service, _driver) = BrailleService::new(None, Arc::new(NullBrailleSink));
        service.configure(Arc::new(BrailleConfig {
            enabled: false,
            ..Default::default()
        }));
        for _ in 0..(MAILBOX_CAP + 8) {
            service.control(BrailleControl::Pan {
                dir: gorca_braille::PanDir::Left,
                step: gorca_braille::PanStep::Cell,
            });
        }
        let drained = service.mailbox.drain();
        assert!(
            matches!(
                drained.first(),
                Some(ServiceCmd::Configure(cfg)) if !cfg.enabled
            ),
            "Configure must never be evicted by controls: {:?}",
            drained.len()
        );
        assert!(drained.len() <= MAILBOX_CAP);

        let (service, _driver) = BrailleService::new(None, Arc::new(NullBrailleSink));
        service.configure(Arc::new(BrailleConfig {
            enabled: false,
            ..Default::default()
        }));
        for id in 0..(MAILBOX_CAP as u64 + 8) {
            service.show(presentation(id));
        }
        let drained = service.mailbox.drain();
        assert!(
            matches!(
                drained.first(),
                Some(ServiceCmd::Configure(cfg)) if !cfg.enabled
            ),
            "Configure must never be evicted by Shows"
        );
        assert!(
            matches!(drained.last(), Some(ServiceCmd::Show(p)) if p.id == PresentId(MAILBOX_CAP as u64 + 7)),
            "newest Show is kept"
        );
        assert!(drained.len() <= MAILBOX_CAP);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn scripted_helper_becomes_ready_forwards_events_and_stops() {
        let helper = script("key('refresh'); route(7); notice(2)", false);
        let sink = Arc::new(RecSink::default());
        let (service, driver) = BrailleService::new(Some(helper.path.clone()), sink.clone());
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(driver.run(shutdown.child_token()));
        service.configure(Arc::new(BrailleConfig {
            enabled: true,
            ..Default::default()
        }));
        wait_until(|| service.link().is_ready()).await;
        wait_until(|| sink.keys.lock().unwrap().len() == 1).await;
        assert_eq!(sink.keys.lock().unwrap()[0], BrailleKey::Refresh);
        let node = gorca_model::NodeKey {
            app: gorca_model::AppId {
                connector: gorca_model::ConnectorId(1),
                serial: 1,
            },
            local: gorca_model::LocalId(5),
        };
        assert_eq!(
            sink.routes.lock().unwrap()[0],
            (PresentId(7), CellRoute::Caret { node, offset: 2 })
        );
        assert!(
            sink.notices
                .lock()
                .unwrap()
                .contains(&BrailleNotice::DisplayLost)
        );
        assert!(sink.links.lock().unwrap().iter().any(BrailleLink::is_ready));

        service.show(presentation(9));
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(service.counters().helper_stall, 0);
        assert_eq!(service.counters().restarts, 1);

        wait_until(|| helper.pid_file.is_file()).await;
        let pid: u32 = std::fs::read_to_string(&helper.pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("driver stops")
            .unwrap();
        wait_until(|| !std::path::Path::new(&format!("/proc/{pid}")).exists()).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unresponsive_helper_is_killed_on_shutdown() {
        let helper = script("", true);
        let sink = Arc::new(RecSink::default());
        let (service, driver) = BrailleService::new(Some(helper.path.clone()), sink);
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(driver.run(shutdown.child_token()));
        service.configure(Arc::new(BrailleConfig {
            enabled: true,
            ..Default::default()
        }));
        wait_until(|| service.link().is_ready()).await;
        wait_until(|| helper.pid_file.is_file()).await;
        let pid: u32 = std::fs::read_to_string(&helper.pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        shutdown.cancel();
        let started = Instant::now();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("driver stops after grace")
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        wait_until(|| !std::path::Path::new(&format!("/proc/{pid}")).exists()).await;
    }
}
