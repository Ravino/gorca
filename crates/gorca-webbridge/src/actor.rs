// SPDX-License-Identifier: GPL-3.0-or-later
//! Daemon bridge actor (ADR-0040 §2.3, W-2a/b): one private Unix socket, one browser extension
//! connection state machine, handshake, origin consent, bounded pending queue, single in-flight
//! dispatch, token bucket, deadlines and content-free counters.
//!
//! Every wait is bounded and the actor never blocks a caller: requests arrive as bounded
//! channel messages, answers return as oneshot messages (ADR-0001 R3).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gorca_doc_source_api::{
    ActivateIntent, ActivationBridge, BridgeActivate, BridgeError, BridgeErrorCode, BridgePhase,
    BridgeReply, BridgeState,
};

use gorca_rt::{BoxFuture, CancellationToken, mpsc, oneshot};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinSet};

use crate::protocol::{
    self, CHROMIUM_EXT_ID, DispatchReply, FIREFOX_EXT_ID, MAX_FRAME, PROTO, ResolvedReply,
    TokenBucket,
};

/// Default request deadline (ADR-0040 §2.5).
pub const DEFAULT_DEADLINE_MS: u16 = 150;
/// Accepted protocol deadline range.
pub const MIN_DEADLINE_MS: u16 = 1;
pub const MAX_DEADLINE_MS: u16 = 1500;

/// Bridge configuration from `[webbridge]` and the runtime directory.
#[derive(Clone, Debug)]
pub struct BridgeConfig {
    /// Dispatch is enabled (`[webbridge] enabled`); default false.
    pub enabled: bool,
    /// `$XDG_RUNTIME_DIR/gorca/webbridge.sock` by default.
    pub socket_path: PathBuf,
    pub allowed_extensions: Vec<String>,
    pub allowed_browsers: Vec<String>,
    pub name_salt: Option<String>,
    pub request_timeout_ms: u16,
    pub max_pending: usize,
    /// Concurrent extension connections accepted at once (Firefox and Chromium can both run).
    pub max_connections: usize,
    pub rate: f64,
    pub burst: u32,
    pub allow_private: bool,
    /// Basenames of allowed native-host executables (default `gorca-webbridge`).
    pub host_exec_allowlist: Vec<String>,
    /// Test-only: skip the `/proc/<pid>/exe` allow-list check (same uid is still required).
    pub allow_same_uid: bool,
}

impl BridgeConfig {
    #[must_use]
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            enabled: false,
            socket_path,
            allowed_extensions: vec![FIREFOX_EXT_ID.to_owned(), CHROMIUM_EXT_ID.to_owned()],
            allowed_browsers: vec!["firefox".to_owned(), "chromium".to_owned()],
            name_salt: None,
            request_timeout_ms: DEFAULT_DEADLINE_MS,
            max_pending: 8,
            max_connections: 8,
            rate: 20.0,
            burst: 40,
            allow_private: false,
            host_exec_allowlist: vec!["gorca-webbridge".to_owned()],
            allow_same_uid: false,
        }
    }

    #[must_use]
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// Default socket path under `$XDG_RUNTIME_DIR`.
#[must_use]
pub fn default_socket_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("gorca").join("webbridge.sock")
}

/// Content-free counters (no text, names, URLs, origins or descriptors).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BridgeCounters {
    pub frames_in: u64,
    pub frames_out: u64,
    pub malformed: u64,
    pub late_replies: u64,
    pub timeouts: u64,
    pub rate_limited: u64,
    pub requests: u64,
    pub hello_ok: u64,
    pub disconnects: u64,
    pub connections: u64,
    pub refused: BTreeMap<String, u64>,
    pub activations: BTreeMap<String, u64>,
}

impl BridgeCounters {
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "frames_in": self.frames_in,
            "frames_out": self.frames_out,
            "malformed": self.malformed,
            "late_replies": self.late_replies,
            "timeouts": self.timeouts,
            "rate_limited": self.rate_limited,
            "requests": self.requests,
            "hello_ok": self.hello_ok,
            "disconnects": self.disconnects,
            "connections": self.connections,
            "refused": self.refused,
            "activations": self.activations,
        })
    }
}

/// Read-only snapshot for diagnostics (never logged with content; origins are included only in
/// the explicit local snapshot, matching `gorca doctor webbridge`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BridgeSnapshot {
    pub state: BridgeState,
    pub enabled: bool,
    pub proto: u16,
    pub socket: PathBuf,
    pub extension_id: Option<String>,
    pub browser: Option<String>,
    pub version: Option<String>,
    pub private: Option<bool>,
    pub origins: Vec<String>,
    pub counters: BridgeCounters,
}

#[derive(Clone, Debug)]
struct ConnMeta {
    extension_id: String,
    browser: String,
    version: String,
    private: bool,
    origins: Vec<String>,
}

#[derive(Debug)]
struct Shared {
    state: watch::Sender<BridgeState>,
    salt: Option<Arc<str>>,
    socket: PathBuf,
    counters: Mutex<BridgeCounters>,
}

impl Shared {
    fn inc<F: FnOnce(&mut BridgeCounters)>(&self, f: F) {
        if let Ok(mut c) = self.counters.lock() {
            f(&mut c);
        }
    }

    fn refuse(&self, code: BridgeErrorCode) {
        self.inc(|c| {
            *c.refused.entry(code.name().to_owned()).or_insert(0) += 1;
        });
    }

    fn state(&self) -> BridgeState {
        *self.state.borrow()
    }

    fn set_state(&self, s: BridgeState) {
        self.state.send_replace(s);
    }
}

/// Cloneable handle used by the doc source and diagnostics.
#[derive(Clone, Debug)]
pub struct BridgeHandle {
    cmd: mpsc::Sender<Cmd>,
    shared: Arc<Shared>,
}

impl BridgeHandle {
    /// Current state (lock-free watch read).
    #[must_use]
    pub fn bridge_state(&self) -> BridgeState {
        self.shared.state()
    }

    /// Content-free counters.
    #[must_use]
    pub fn counters(&self) -> BridgeCounters {
        self.shared
            .counters
            .lock()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    /// Read-only snapshot including connection metadata and origin grants.
    pub async fn snapshot(&self) -> Option<BridgeSnapshot> {
        let (tx, rx) = oneshot::channel();
        self.cmd.try_send(Cmd::Snapshot { reply: tx }).ok()?;
        tokio::time::timeout(Duration::from_millis(500), rx)
            .await
            .ok()?
            .ok()
    }

    /// Ping the extension with a bounded deadline.
    pub async fn ping(&self, deadline_ms: u16) -> Result<(), BridgeError> {
        if !(MIN_DEADLINE_MS..=MAX_DEADLINE_MS).contains(&deadline_ms) {
            return Err(BridgeError::new(
                BridgeErrorCode::Malformed,
                BridgePhase::PreDispatch,
            ));
        }
        let (tx, rx) = oneshot::channel();
        self.cmd
            .try_send(Cmd::Ping {
                deadline_ms,
                reply: tx,
            })
            .map_err(|_| BridgeError::new(BridgeErrorCode::Busy, BridgePhase::PreDispatch))?;
        let wait = Duration::from_millis(u64::from(deadline_ms) + 100);
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(BridgeError::new(
                BridgeErrorCode::Disconnected,
                BridgePhase::PreDispatch,
            )),
            Err(_) => Err(BridgeError::new(
                BridgeErrorCode::Timeout,
                BridgePhase::PreDispatch,
            )),
        }
    }
}

impl ActivationBridge for BridgeHandle {
    fn state(&self) -> BridgeState {
        self.shared.state()
    }

    fn name_hash(&self, name: &str) -> Option<Arc<str>> {
        let salt = self.shared.salt.as_deref()?;
        Some(Arc::from(protocol::name_hash(salt, name)))
    }

    fn activate(
        &self,
        req: BridgeActivate,
    ) -> BoxFuture<'static, Result<BridgeReply, BridgeError>> {
        let me = self.clone();
        Box::pin(async move { me.activate(req).await })
    }
}

impl BridgeHandle {
    async fn activate(&self, req: BridgeActivate) -> Result<BridgeReply, BridgeError> {
        if !(MIN_DEADLINE_MS..=MAX_DEADLINE_MS).contains(&req.deadline_ms) {
            return Err(BridgeError::new(
                BridgeErrorCode::Malformed,
                BridgePhase::PreDispatch,
            ));
        }
        let (tx, rx) = oneshot::channel();
        self.cmd
            .try_send(Cmd::Activate {
                req: Box::new(req.clone()),
                reply: tx,
            })
            .map_err(|_| BridgeError::new(BridgeErrorCode::Busy, BridgePhase::PreDispatch))?;
        let wait = Duration::from_millis(u64::from(req.deadline_ms) * 2 + 100);
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(BridgeError::new(
                BridgeErrorCode::Disconnected,
                BridgePhase::Dispatched,
            )),
            Err(_) => Err(BridgeError::new(
                BridgeErrorCode::Timeout,
                BridgePhase::Dispatched,
            )),
        }
    }
}

/// The owned actor task. Start with [`Bridge::bind`], then run it under a shutdown token.
pub struct Bridge {
    config: BridgeConfig,
    listener: UnixListener,
    shared: Arc<Shared>,
    cmd_rx: mpsc::Receiver<Cmd>,
    event_tx: mpsc::Sender<Event>,
    event_rx: mpsc::Receiver<Event>,
    tasks: JoinSet<()>,
}

struct Conn {
    id: u64,
    writer: mpsc::Sender<Vec<u8>>,
    meta: Option<ConnMeta>,
    reader: AbortHandle,
}

impl std::fmt::Debug for Bridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bridge")
            .field("socket", &self.config.socket_path)
            .finish_non_exhaustive()
    }
}

impl Bridge {
    /// Bind the socket and prepare the actor. The socket is mode 0600 under a 0700 directory.
    pub fn bind(config: BridgeConfig) -> Result<(BridgeHandle, Self), std::io::Error> {
        if let Some(parent) = config.socket_path.parent() {
            std::fs::create_dir_all(parent)?;
            let _ = std::fs::set_permissions(
                parent,
                std::os::unix::fs::PermissionsExt::from_mode(0o700),
            );
        }
        if config.socket_path.exists() {
            let _ = std::fs::remove_file(&config.socket_path);
        }
        let listener = UnixListener::bind(&config.socket_path)?;
        std::fs::set_permissions(
            &config.socket_path,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )?;
        let salt = if let Some(s) = &config.name_salt {
            Some(Arc::<str>::from(s.as_str()))
        } else {
            let mut buf = [0u8; 16];
            getrandom::fill(&mut buf).map_err(|e| std::io::Error::other(format!("random: {e}")))?;
            let mut s = String::with_capacity(32);
            for b in buf {
                use std::fmt::Write as _;
                let _ = write!(s, "{b:02x}");
            }
            Some(Arc::from(s))
        };
        let (state_tx, _state_rx) = watch::channel(BridgeState::Connecting);
        let shared = Arc::new(Shared {
            state: state_tx,
            salt,
            socket: config.socket_path.clone(),
            counters: Mutex::new(BridgeCounters::default()),
        });
        let (cmd_tx, cmd_rx) = mpsc::channel(32);
        let (event_tx, event_rx) = mpsc::channel(64);
        let handle = BridgeHandle {
            cmd: cmd_tx,
            shared: Arc::clone(&shared),
        };
        let actor = Self {
            config,
            listener,
            shared,
            cmd_rx,
            event_tx,
            event_rx,
            tasks: JoinSet::new(),
        };
        Ok((handle, actor))
    }

    /// Run until `shutdown` is cancelled. Owns all connection tasks and cleans up the socket.
    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), BridgeErrorCode> {
        let mut bucket = TokenBucket::new(self.config.rate, self.config.burst, Instant::now());
        let mut conns: HashMap<u64, Conn> = HashMap::new();
        let mut next_conn = 0u64;
        let mut next_rid = 1u64;
        let mut pending: HashMap<u64, Pending> = HashMap::new();

        loop {
            let deadline = pending.values().map(|p| p.deadline).min();
            let sleep = async move {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(sleep);
            tokio::select! {
                biased;
                () = shutdown.cancelled() => {
                    fail_all(&self.shared, &mut pending);
                    break;
                }
                res = self.listener.accept() => {
                    match res {
                        Ok((stream, _)) => {
                            next_conn = next_conn.saturating_add(1);
                            self.accept_conn(stream, next_conn, &mut conns);
                        }
                        Err(_) => break,
                    }
                }
                cmd = self.cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break };
                    self.on_cmd(cmd, &mut conns, &mut next_rid, &mut pending, &mut bucket);
                }
                ev = self.event_rx.recv() => {
                    let Some(ev) = ev else { break };
                    self.on_event(ev, &mut conns, &mut next_rid, &mut pending);
                }
                () = &mut sleep => {
                    self.expire_deadlines(&conns, &mut next_rid, &mut pending);
                }
            }
        }
        self.tasks.abort_all();
        while self.tasks.join_next().await.is_some() {}
        self.shared.set_state(BridgeState::Absent);
        let _ = std::fs::remove_file(&self.config.socket_path);
        Ok(())
    }

    fn accept_conn(&mut self, stream: UnixStream, id: u64, conns: &mut HashMap<u64, Conn>) {
        let cred = gorca_identity::peer_cred(&stream).ok();
        let own = gorca_identity::effective_uid();
        let Some(cred) = cred else {
            self.shared.refuse(BridgeErrorCode::Forbidden);
            return;
        };
        if cred.uid != own {
            self.shared.refuse(BridgeErrorCode::Forbidden);
            return;
        }
        if !self.config.allow_same_uid {
            let exe = std::fs::read_link(format!("/proc/{}/exe", cred.pid))
                .map(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            if !self.config.host_exec_allowlist.iter().any(|a| a == &exe) {
                self.shared.refuse(BridgeErrorCode::Forbidden);
                return;
            }
        }
        if conns.len() >= self.config.max_connections {
            self.shared.refuse(BridgeErrorCode::Forbidden);
            return;
        }
        self.shared.inc(|c| c.connections += 1);
        // Connections coexist: Firefox and Chromium (or two browser processes) never evict each
        // other; pending work is bound to the connection that owns it.
        let (r, mut w) = stream.into_split();
        let (wtx, mut wrx) = mpsc::channel::<Vec<u8>>(16);
        let evt = self.event_tx.clone();
        let writer = async move {
            while let Some(bytes) = wrx.recv().await {
                if w.write_all(&bytes).await.is_err() || w.flush().await.is_err() {
                    break;
                }
            }
            let _ = evt.send(Event::Closed { conn: id }).await;
        };
        self.tasks.spawn(writer);
        let evt = self.event_tx.clone();
        let reader = async move {
            let mut r = r;
            loop {
                match protocol::read_frame_async(&mut r, MAX_FRAME).await {
                    Ok(Some(msg)) => {
                        if evt.send(Event::Frame { conn: id, msg }).await.is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(code) => {
                        let _ = evt.send(Event::Malformed { conn: id, code }).await;
                        break;
                    }
                }
            }
            let _ = evt.send(Event::Closed { conn: id }).await;
        };
        let reader = self.tasks.spawn(reader);
        conns.insert(
            id,
            Conn {
                id,
                writer: wtx,
                meta: None,
                reader,
            },
        );
        self.recompute_state(conns);
    }

    /// Publish the aggregate bridge state: Ready while at least one permitted extension is
    /// connected, Connecting while a handshake is pending, Stale when no connection is left.
    fn recompute_state(&mut self, conns: &HashMap<u64, Conn>) {
        let state = if conns.values().any(|c| c.meta.is_some()) {
            BridgeState::Ready { proto: PROTO }
        } else if conns.is_empty() {
            BridgeState::Stale
        } else {
            BridgeState::Connecting
        };
        self.shared.set_state(state);
    }

    fn send_to(
        &self,
        conns: &HashMap<u64, Conn>,
        cid: u64,
        value: &Value,
    ) -> Result<(), BridgeErrorCode> {
        let Some(c) = conns.get(&cid) else {
            return Err(BridgeErrorCode::Disconnected);
        };
        let bytes = protocol::encode_frame(value)?;
        if c.writer.try_send(bytes).is_err() {
            return Err(BridgeErrorCode::Disconnected);
        }
        self.shared.inc(|x| x.frames_out += 1);
        Ok(())
    }

    fn on_cmd(
        &mut self,
        cmd: Cmd,
        conns: &mut HashMap<u64, Conn>,
        next_rid: &mut u64,
        pending: &mut HashMap<u64, Pending>,
        bucket: &mut TokenBucket,
    ) {
        match cmd {
            Cmd::Snapshot { reply } => {
                let _ = reply.send(self.snapshot(conns));
            }
            Cmd::Ping { deadline_ms, reply } => {
                let cid = match self.precheck(conns, pending, None, None, deadline_ms) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        return;
                    }
                };
                let rid = *next_rid;
                *next_rid = next_rid.saturating_add(1);
                let frame = protocol::ping_frame(rid, deadline_ms);
                if self.send_to(conns, cid, &frame).is_err() {
                    let _ = reply.send(Err(BridgeError::new(
                        BridgeErrorCode::Disconnected,
                        BridgePhase::PreDispatch,
                    )));
                    return;
                }
                self.shared.inc(|x| x.requests += 1);
                let deadline =
                    tokio::time::Instant::now() + Duration::from_millis(u64::from(deadline_ms));
                pending.insert(
                    rid,
                    Pending {
                        conn: cid,
                        deadline,
                        kind: PendingKind::Ping { reply },
                    },
                );
            }
            Cmd::Activate { req, reply } => {
                let req = *req;
                let intent = intent_name(req.intent);
                if protocol::validate_origin(&req.origin).is_err() {
                    self.shared.refuse(BridgeErrorCode::Malformed);
                    let _ = reply.send(Err(BridgeError::new(
                        BridgeErrorCode::Malformed,
                        BridgePhase::PreDispatch,
                    )));
                    return;
                }
                let descriptor = match protocol::descriptor_json(&req.descriptor) {
                    Ok(d) => d,
                    Err(code) => {
                        self.shared.refuse(code);
                        let _ = reply.send(Err(BridgeError::new(code, BridgePhase::PreDispatch)));
                        return;
                    }
                };
                let origin = req.origin.clone();
                let cid = match self.precheck(
                    conns,
                    pending,
                    req.browser.as_deref(),
                    Some(&origin),
                    req.deadline_ms,
                ) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        return;
                    }
                };
                if !bucket.allow(Instant::now()) {
                    self.shared.inc(|x| x.rate_limited += 1);
                    self.shared.refuse(BridgeErrorCode::RateLimited);
                    let _ = reply.send(Err(BridgeError::new(
                        BridgeErrorCode::RateLimited,
                        BridgePhase::PreDispatch,
                    )));
                    return;
                }
                let rid = *next_rid;
                *next_rid = next_rid.saturating_add(1);
                let frame =
                    protocol::resolve_frame(rid, &origin, &descriptor, intent, req.deadline_ms);
                if self.send_to(conns, cid, &frame).is_err() {
                    self.shared.refuse(BridgeErrorCode::Disconnected);
                    let _ = reply.send(Err(BridgeError::new(
                        BridgeErrorCode::Disconnected,
                        BridgePhase::PreDispatch,
                    )));
                    return;
                }
                self.shared.inc(|x| x.requests += 1);
                let deadline =
                    tokio::time::Instant::now() + Duration::from_millis(u64::from(req.deadline_ms));
                pending.insert(
                    rid,
                    Pending {
                        conn: cid,
                        deadline,
                        kind: PendingKind::Resolve(ActivateJob {
                            req,
                            reply: Some(reply),
                            handle: None,
                            deadline,
                        }),
                    },
                );
            }
        }
    }

    fn precheck(
        &self,
        conns: &HashMap<u64, Conn>,
        pending: &HashMap<u64, Pending>,
        browser: Option<&str>,
        origin: Option<&str>,
        deadline_ms: u16,
    ) -> Result<u64, BridgeError> {
        if !(MIN_DEADLINE_MS..=MAX_DEADLINE_MS).contains(&deadline_ms) {
            return Err(BridgeError::new(
                BridgeErrorCode::Malformed,
                BridgePhase::PreDispatch,
            ));
        }
        if !self.config.enabled {
            return Err(self.refuse_err(BridgeErrorCode::NotEnabled, BridgePhase::PreDispatch));
        }
        let ready: Vec<&Conn> = conns.values().filter(|c| c.meta.is_some()).collect();
        if ready.is_empty() {
            return Err(self.refuse_err(BridgeErrorCode::NotReady, BridgePhase::PreDispatch));
        }
        let by_browser: Vec<&Conn> = if let Some(hint) = browser {
            ready
                .into_iter()
                .filter(|c| c.meta.as_ref().is_some_and(|m| m.browser == hint))
                .collect()
        } else {
            ready
        };
        if by_browser.is_empty() {
            return Err(self.refuse_err(BridgeErrorCode::NotReady, BridgePhase::PreDispatch));
        }
        let usable: Vec<&Conn> = by_browser
            .into_iter()
            .filter(|c| {
                c.meta
                    .as_ref()
                    .is_some_and(|m| self.config.allow_private || !m.private)
            })
            .collect();
        if usable.is_empty() {
            return Err(self.refuse_err(BridgeErrorCode::Private, BridgePhase::PreDispatch));
        }
        let matching: Vec<&Conn> = if let Some(origin) = origin {
            usable
                .into_iter()
                .filter(|c| {
                    c.meta.as_ref().is_some_and(|m| {
                        m.origins
                            .iter()
                            .any(|pat| protocol::origin_matches_pattern(pat, origin))
                    })
                })
                .collect()
        } else {
            usable
        };
        if matching.is_empty() {
            return Err(self.refuse_err(BridgeErrorCode::Denied, BridgePhase::PreDispatch));
        }
        if pending.len() >= self.config.max_pending {
            return Err(self.refuse_err(BridgeErrorCode::Busy, BridgePhase::PreDispatch));
        }
        let c = matching
            .into_iter()
            .max_by_key(|c| c.id)
            .ok_or_else(|| self.refuse_err(BridgeErrorCode::NotReady, BridgePhase::PreDispatch))?;
        Ok(c.id)
    }

    fn refuse_err(&self, code: BridgeErrorCode, phase: BridgePhase) -> BridgeError {
        self.shared.refuse(code);
        BridgeError::new(code, phase)
    }

    fn on_event(
        &mut self,
        ev: Event,
        conns: &mut HashMap<u64, Conn>,
        next_rid: &mut u64,
        pending: &mut HashMap<u64, Pending>,
    ) {
        match ev {
            Event::Frame { conn: cid, msg } => {
                if conns.contains_key(&cid) {
                    self.on_frame(cid, &msg, conns, next_rid, pending);
                }
            }
            Event::Malformed { conn: cid, code } => {
                self.shared.inc(|c| c.malformed += 1);
                if conns.contains_key(&cid) {
                    let err = protocol::error_frame(0, code);
                    let _ = self.send_to(conns, cid, &err);
                    self.disconnect(cid, conns, pending);
                }
            }
            Event::Closed { conn: cid } => {
                if conns.contains_key(&cid) {
                    self.disconnect(cid, conns, pending);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_frame(
        &mut self,
        cid: u64,
        msg: &Value,
        conns: &mut HashMap<u64, Conn>,
        next_rid: &mut u64,
        pending: &mut HashMap<u64, Pending>,
    ) {
        self.shared.inc(|c| c.frames_in += 1);
        let mtype = msg.get("type").and_then(Value::as_str).unwrap_or("");
        if mtype == "hello" {
            self.handle_hello(cid, msg, conns, pending);
            return;
        }
        let hello_done = conns.get(&cid).is_some_and(|c| c.meta.is_some());
        if !hello_done {
            self.shared.inc(|c| c.malformed += 1);
            let err = protocol::error_frame(0, BridgeErrorCode::Malformed);
            let _ = self.send_to(conns, cid, &err);
            self.disconnect(cid, conns, pending);
            return;
        }
        if mtype == "permissions" {
            let origins = match msg.get("origins") {
                Some(Value::Array(a)) if a.len() <= 64 => a,
                _ => {
                    self.shared.inc(|c| c.malformed += 1);
                    return;
                }
            };
            let mut clean = Vec::with_capacity(origins.len());
            for o in origins {
                if let Some(s) = o.as_str().filter(|s| !s.is_empty() && s.len() <= 256) {
                    clean.push(s.to_owned());
                } else {
                    self.shared.inc(|c| c.malformed += 1);
                    return;
                }
            }
            if let Some(c) = conns.get_mut(&cid)
                && let Some(m) = c.meta.as_mut()
            {
                m.origins.clone_from(&clean);
            }
            return;
        }
        if mtype == "error" {
            let rid = protocol::reply_id(msg);
            let code = protocol::error_frame_code(msg).unwrap_or(BridgeErrorCode::Malformed);
            let Some(rid) = rid else {
                self.shared.inc(|c| c.malformed += 1);
                return;
            };
            let Some(p) = pending.remove(&rid).filter(|p| p.conn == cid) else {
                self.shared.inc(|c| c.late_replies += 1);
                return;
            };
            self.fail_pending(p, code, conns, next_rid);
            return;
        }
        if matches!(
            mtype,
            "resolved" | "dispatched" | "released" | "invalidated" | "pong" | "status_reply"
        ) {
            let Some(rid) = msg.get("id").and_then(Value::as_u64) else {
                self.shared.inc(|c| c.malformed += 1);
                return;
            };
            let Some(p) = pending.remove(&rid).filter(|p| p.conn == cid) else {
                // Release/invalidate acknowledgements are best-effort cleanup; a reply that
                // arrives after its handle was already dropped is not a protocol anomaly.
                if !matches!(mtype, "released" | "invalidated") {
                    self.shared.inc(|c| c.late_replies += 1);
                }
                return;
            };
            match p.kind {
                PendingKind::Resolve(job) => {
                    if mtype != "resolved" {
                        self.shared.inc(|c| c.malformed += 1);
                        finish_job(
                            &self.shared,
                            job,
                            Err(BridgeError::new(
                                BridgeErrorCode::Malformed,
                                BridgePhase::PreDispatch,
                            )),
                        );
                        return;
                    }
                    match protocol::validate_resolve_reply(msg) {
                        Ok(ResolvedReply::Handle(handle)) => {
                            let mut job = job;
                            job.handle = Some(handle);
                            let Some(handle) = job.handle.as_deref().map(str::to_owned) else {
                                return;
                            };
                            if dispatch_in_flight(pending, cid) {
                                self.send_release(
                                    conns,
                                    cid,
                                    &handle,
                                    job.req.deadline_ms,
                                    next_rid,
                                );
                                finish_job(
                                    &self.shared,
                                    job,
                                    Err(BridgeError::new(
                                        BridgeErrorCode::Busy,
                                        BridgePhase::PreDispatch,
                                    )),
                                );
                                return;
                            }
                            let remaining = job
                                .deadline
                                .saturating_duration_since(tokio::time::Instant::now());
                            if remaining.is_zero() {
                                self.send_release(
                                    conns,
                                    cid,
                                    &handle,
                                    job.req.deadline_ms,
                                    next_rid,
                                );
                                self.shared.inc(|c| c.timeouts += 1);
                                finish_job(
                                    &self.shared,
                                    job,
                                    Err(BridgeError::new(
                                        BridgeErrorCode::Timeout,
                                        BridgePhase::PreDispatch,
                                    )),
                                );
                                return;
                            }
                            let ms = u16::try_from(
                                remaining.as_millis().clamp(1, u128::from(MAX_DEADLINE_MS)),
                            )
                            .unwrap_or(DEFAULT_DEADLINE_MS);
                            let rid = *next_rid;
                            *next_rid = next_rid.saturating_add(1);
                            let frame = protocol::dispatch_frame(
                                rid,
                                &handle,
                                job.req.intent.recipe().name(),
                                ms,
                            );
                            if self.send_to(conns, cid, &frame).is_err() {
                                finish_job(
                                    &self.shared,
                                    job,
                                    Err(BridgeError::new(
                                        BridgeErrorCode::Disconnected,
                                        BridgePhase::PreDispatch,
                                    )),
                                );
                                return;
                            }
                            self.shared.inc(|x| x.requests += 1);
                            let deadline = job.deadline;
                            pending.insert(
                                rid,
                                Pending {
                                    conn: cid,
                                    deadline,
                                    kind: PendingKind::Dispatch(job),
                                },
                            );
                        }
                        Ok(ResolvedReply::Error(code)) => {
                            finish_job(
                                &self.shared,
                                job,
                                Err(BridgeError::new(code, BridgePhase::PreDispatch)),
                            );
                        }
                        Err(code) => {
                            self.shared.inc(|c| c.malformed += 1);
                            finish_job(
                                &self.shared,
                                job,
                                Err(BridgeError::new(code, BridgePhase::PreDispatch)),
                            );
                        }
                    }
                }
                PendingKind::Dispatch(mut job) => {
                    let handle = job.handle.take();
                    if let Some(h) = handle {
                        self.send_release(conns, cid, &h, job.req.deadline_ms, next_rid);
                    }
                    if mtype != "dispatched" {
                        self.shared.inc(|c| c.malformed += 1);
                        finish_job(
                            &self.shared,
                            job,
                            Err(BridgeError::new(
                                BridgeErrorCode::Malformed,
                                BridgePhase::Dispatched,
                            )),
                        );
                        return;
                    }
                    match protocol::validate_dispatch_reply(msg) {
                        Ok(DispatchReply::Dispatched(d)) => finish_job(
                            &self.shared,
                            job,
                            Ok(BridgeReply {
                                delivered: d.delivered,
                                cancelled: d.cancelled,
                                focused: d.focused,
                            }),
                        ),
                        Ok(DispatchReply::Error(code)) => finish_job(
                            &self.shared,
                            job,
                            Err(BridgeError::new(code, BridgePhase::Dispatched)),
                        ),
                        Err(code) => {
                            self.shared.inc(|c| c.malformed += 1);
                            finish_job(
                                &self.shared,
                                job,
                                Err(BridgeError::new(code, BridgePhase::Dispatched)),
                            );
                        }
                    }
                }
                PendingKind::Ping { reply } => {
                    if mtype == "pong" {
                        let _ = reply.send(Ok(()));
                    } else {
                        let _ = reply.send(Err(BridgeError::new(
                            BridgeErrorCode::Malformed,
                            BridgePhase::PreDispatch,
                        )));
                    }
                }
            }
            return;
        }
        self.shared.inc(|c| c.malformed += 1);
    }

    fn fail_pending(
        &mut self,
        p: Pending,
        code: BridgeErrorCode,
        conns: &HashMap<u64, Conn>,
        next_rid: &mut u64,
    ) {
        let cid = p.conn;
        match p.kind {
            PendingKind::Resolve(job) => finish_job(
                &self.shared,
                job,
                Err(BridgeError::new(code, BridgePhase::PreDispatch)),
            ),
            PendingKind::Dispatch(mut job) => {
                if let Some(h) = job.handle.take() {
                    self.send_release(conns, cid, &h, job.req.deadline_ms, next_rid);
                }
                finish_job(
                    &self.shared,
                    job,
                    Err(BridgeError::new(code, BridgePhase::Dispatched)),
                );
            }
            PendingKind::Ping { reply } => {
                let _ = reply.send(Err(BridgeError::new(code, BridgePhase::PreDispatch)));
            }
        }
    }

    fn refuse_hello(
        &mut self,
        cid: u64,
        code: BridgeErrorCode,
        conns: &mut HashMap<u64, Conn>,
        pending: &mut HashMap<u64, Pending>,
    ) {
        let ack = protocol::hello_ack_error(code);
        let _ = self.send_to(conns, cid, &ack);
        self.disconnect(cid, conns, pending);
        if conns.is_empty() {
            self.shared.set_state(BridgeState::Denied);
        } else {
            self.recompute_state(conns);
        }
    }

    fn handle_hello(
        &mut self,
        cid: u64,
        msg: &Value,
        conns: &mut HashMap<u64, Conn>,
        pending: &mut HashMap<u64, Pending>,
    ) {
        let hello = match protocol::validate_hello(msg) {
            Ok(h) => h,
            Err(code) => {
                self.shared.inc(|c| c.malformed += 1);
                self.shared.refuse(code);
                self.refuse_hello(cid, code, conns, pending);
                return;
            }
        };
        if hello.proto != u32::from(PROTO) {
            self.shared.refuse(BridgeErrorCode::VersionMismatch);
            self.refuse_hello(cid, BridgeErrorCode::VersionMismatch, conns, pending);
            return;
        }
        if !self
            .config
            .allowed_extensions
            .iter()
            .any(|e| e == &hello.extension_id)
            || !self
                .config
                .allowed_browsers
                .iter()
                .any(|b| b == &hello.browser)
        {
            self.shared.refuse(BridgeErrorCode::Forbidden);
            self.refuse_hello(cid, BridgeErrorCode::Forbidden, conns, pending);
            return;
        }
        if hello.private && !self.config.allow_private {
            self.shared.refuse(BridgeErrorCode::Private);
            self.refuse_hello(cid, BridgeErrorCode::Private, conns, pending);
            return;
        }
        let meta = ConnMeta {
            extension_id: hello.extension_id,
            browser: hello.browser,
            version: hello.version,
            private: hello.private,
            origins: hello.origins,
        };
        if let Some(c) = conns.get_mut(&cid) {
            c.meta = Some(meta);
        }
        self.shared.inc(|c| c.hello_ok += 1);
        let salt = self.shared.salt.as_deref().unwrap_or_default().to_owned();
        let ack = protocol::hello_ack_ok(&salt, self.config.enabled);
        let _ = self.send_to(conns, cid, &ack);
        self.recompute_state(conns);
    }

    fn disconnect(
        &mut self,
        cid: u64,
        conns: &mut HashMap<u64, Conn>,
        pending: &mut HashMap<u64, Pending>,
    ) {
        let Some(c) = conns.remove(&cid) else {
            return;
        };
        c.reader.abort();
        fail_conn_pending(&self.shared, cid, pending);
        self.shared.inc(|c| c.disconnects += 1);
        self.recompute_state(conns);
    }

    fn expire_deadlines(
        &mut self,
        conns: &HashMap<u64, Conn>,
        next_rid: &mut u64,
        pending: &mut HashMap<u64, Pending>,
    ) {
        let now = tokio::time::Instant::now();
        let expired: Vec<u64> = pending
            .iter()
            .filter(|(_, p)| p.deadline <= now)
            .map(|(rid, _)| *rid)
            .collect();
        for rid in expired {
            let Some(Pending {
                conn: cid, kind, ..
            }) = pending.remove(&rid)
            else {
                continue;
            };
            match kind {
                PendingKind::Resolve(job) => {
                    self.shared.inc(|c| c.timeouts += 1);
                    finish_job(
                        &self.shared,
                        job,
                        Err(BridgeError::new(
                            BridgeErrorCode::Timeout,
                            BridgePhase::PreDispatch,
                        )),
                    );
                }
                PendingKind::Dispatch(mut job) => {
                    self.shared.inc(|c| c.timeouts += 1);
                    if let Some(h) = job.handle.take() {
                        self.send_release(conns, cid, &h, job.req.deadline_ms, next_rid);
                    }
                    finish_job(
                        &self.shared,
                        job,
                        Err(BridgeError::new(
                            BridgeErrorCode::Timeout,
                            BridgePhase::Dispatched,
                        )),
                    );
                }
                PendingKind::Ping { reply } => {
                    let _ = reply.send(Err(BridgeError::new(
                        BridgeErrorCode::Timeout,
                        BridgePhase::PreDispatch,
                    )));
                }
            }
        }
    }

    fn send_release(
        &mut self,
        conns: &HashMap<u64, Conn>,
        cid: u64,
        handle: &str,
        deadline_ms: u16,
        next_rid: &mut u64,
    ) {
        if !conns.contains_key(&cid) {
            return;
        }
        let rid = *next_rid;
        *next_rid = next_rid.saturating_add(1);
        let frame = protocol::release_frame(rid, handle, deadline_ms.max(MIN_DEADLINE_MS));
        let _ = self.send_to(conns, cid, &frame);
    }

    fn snapshot(&self, conns: &HashMap<u64, Conn>) -> BridgeSnapshot {
        // Show the newest handshaken client; other connections remain active and routable.
        let meta = conns
            .values()
            .filter(|c| c.meta.is_some())
            .max_by_key(|c| c.id)
            .and_then(|c| c.meta.clone());
        BridgeSnapshot {
            state: self.shared.state(),
            enabled: self.config.enabled,
            proto: PROTO,
            socket: self.shared.socket.clone(),
            extension_id: meta.as_ref().map(|m| m.extension_id.clone()),
            browser: meta.as_ref().map(|m| m.browser.clone()),
            version: meta.as_ref().map(|m| m.version.clone()),
            private: meta.as_ref().map(|m| m.private),
            origins: meta.map(|m| m.origins).unwrap_or_default(),
            counters: self
                .shared
                .counters
                .lock()
                .map(|c| c.clone())
                .unwrap_or_default(),
        }
    }
}

enum Cmd {
    Activate {
        req: Box<BridgeActivate>,
        reply: oneshot::Sender<Result<BridgeReply, BridgeError>>,
    },
    Snapshot {
        reply: oneshot::Sender<BridgeSnapshot>,
    },
    Ping {
        deadline_ms: u16,
        reply: oneshot::Sender<Result<(), BridgeError>>,
    },
}

enum Event {
    Frame { conn: u64, msg: Value },
    Malformed { conn: u64, code: BridgeErrorCode },
    Closed { conn: u64 },
}

struct ActivateJob {
    req: BridgeActivate,
    reply: Option<oneshot::Sender<Result<BridgeReply, BridgeError>>>,
    handle: Option<String>,
    deadline: tokio::time::Instant,
}

struct Pending {
    conn: u64,
    deadline: tokio::time::Instant,
    kind: PendingKind,
}

enum PendingKind {
    Resolve(ActivateJob),
    Dispatch(ActivateJob),
    Ping {
        reply: oneshot::Sender<Result<(), BridgeError>>,
    },
}

fn dispatch_in_flight(pending: &HashMap<u64, Pending>, cid: u64) -> bool {
    pending
        .values()
        .any(|p| p.conn == cid && matches!(p.kind, PendingKind::Dispatch(_)))
}

fn intent_name(intent: ActivateIntent) -> &'static str {
    match intent {
        ActivateIntent::Primary => "primary",
        ActivateIntent::DoubleClick => "double_click",
        ActivateIntent::ContextMenu => "context_menu",
        ActivateIntent::Toggle => "toggle",
        ActivateIntent::Select => "select",
        ActivateIntent::Expand => "expand",
    }
}

fn finish_job(shared: &Shared, mut job: ActivateJob, result: Result<BridgeReply, BridgeError>) {
    let mech = match &result {
        Ok(r) => {
            if r.delivered {
                "dispatch"
            } else {
                "no_effect"
            }
        }
        Err(_) => "failed",
    };
    shared.inc(|c| {
        *c.activations.entry(mech.to_owned()).or_insert(0) += 1;
    });
    if let Err(e) = &result {
        shared.refuse(e.code);
    }
    if let Some(tx) = job.reply.take() {
        let _ = tx.send(result);
    }
}

fn fail_conn_pending(shared: &Shared, cid: u64, pending: &mut HashMap<u64, Pending>) {
    let rids: Vec<u64> = pending
        .iter()
        .filter(|(_, p)| p.conn == cid)
        .map(|(r, _)| *r)
        .collect();
    for rid in rids {
        let Some(p) = pending.remove(&rid) else {
            continue;
        };
        match p.kind {
            PendingKind::Resolve(job) => finish_job(
                shared,
                job,
                Err(BridgeError::new(
                    BridgeErrorCode::Disconnected,
                    BridgePhase::PreDispatch,
                )),
            ),
            PendingKind::Dispatch(job) => finish_job(
                shared,
                job,
                Err(BridgeError::new(
                    BridgeErrorCode::Disconnected,
                    BridgePhase::Dispatched,
                )),
            ),
            PendingKind::Ping { reply } => {
                let _ = reply.send(Err(BridgeError::new(
                    BridgeErrorCode::Disconnected,
                    BridgePhase::PreDispatch,
                )));
            }
        }
    }
}

fn fail_all(shared: &Shared, pending: &mut HashMap<u64, Pending>) {
    let rids: Vec<u64> = pending.keys().copied().collect();
    for rid in rids {
        let Some(p) = pending.remove(&rid) else {
            continue;
        };
        match p.kind {
            PendingKind::Resolve(job) => finish_job(
                shared,
                job,
                Err(BridgeError::new(
                    BridgeErrorCode::Disconnected,
                    BridgePhase::PreDispatch,
                )),
            ),
            PendingKind::Dispatch(job) => finish_job(
                shared,
                job,
                Err(BridgeError::new(
                    BridgeErrorCode::Disconnected,
                    BridgePhase::Dispatched,
                )),
            ),
            PendingKind::Ping { reply } => {
                let _ = reply.send(Err(BridgeError::new(
                    BridgeErrorCode::Disconnected,
                    BridgePhase::PreDispatch,
                )));
            }
        }
    }
}
