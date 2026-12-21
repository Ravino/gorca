// SPDX-License-Identifier: GPL-3.0-or-later
//! One producer connection = one app scope (ADR-0014 sections 4.5, 4.6, 5.1).
//!
//! A session owns its task: handshake (`Hello` bounded 64 KiB, 2 s startup deadline), identity
//! and `AppInfo` assembly, registration through the core registrar, per-frame decode/apply with
//! panic containment, coalesced event/snapshot emission, local query service with a FIFO request
//! drain, action frames, backpressure and cancellation. No text from the tree is ever logged.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_connector_api::{
    AppIdentity, AppPort, AppRegistrar, BackendError, BackendOp, BackendReply, BackendRequest,
    ConnectorCaps, PortError, ProcessIdentity as ApiProcessIdentity, RegistrarError, ScopeKey,
};
use gorca_model::{
    AppId, AppInfo, AppLifecycle, CaretOrigin, LazyText, LocalId, NodeEvent, NodeKey, Politeness,
    SnapshotBatch, TextDelta,
};
use gorca_rt::{CancellationToken, Clock, Deadline, mpsc};
use gorca_sem_accesskit::{
    APP_ROOT_LOCAL, Applied, CONTRACT_VERSION, DerivedEvent, Limits, SessionDecision, SessionGuard,
    TextDiff, TreeId, TreeState, TreeUpdate, UpdateError, diff_text, web_engine_of_toolkit,
};
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::timeout_at;

use crate::AccessKitState;
use crate::identity::{PeerIdentity, build_app_info, resolve_unix_peer, with_app_root};
use crate::protocol::{FrameKind, Hello, ProtocolError, decode_close, decode_hello, decode_update};
use crate::query::{QueryEnv, handle_op};
use crate::snapshot::{approx_snapshot_bytes, snapshot_for_local};
use crate::state::CloseReason;
use crate::transport::{Accepted, ChannelFrame, Inbound, RawPacket, SessionIo};

/// Startup handshake deadline for Hello (ADR-0014 section 4.5).
const HELLO_DEADLINE: Duration = Duration::from_secs(2);
/// Maximum Update frames buffered before Hello is accepted (bounded by count, bytes and nodes).
const MAX_PRE_HELLO_UPDATES: usize = 8;
const MAX_PRE_HELLO_BYTES: usize = 1024 * 1024;
const MAX_PRE_HELLO_NODES: usize = 4096;
/// Maximum frames processed in one read tick and the work budget (ADR-0014 section 4.6).
const MAX_BATCH_FRAMES: usize = 64;
const TICK_BUDGET: Duration = Duration::from_millis(2);
/// Maximum requests drained in one batch.
const MAX_REQUEST_BATCH: usize = 32;
/// Large structural/full updates run off the session task with a bounded wall-clock budget.
const LARGE_UPDATE_BUDGET: Duration = Duration::from_millis(100);
const LARGE_UPDATE_NODES: usize = 1024;
const LARGE_TREE_NODES: usize = 2048;
type PendingUpdate = (TreeUpdate, Option<OwnedSemaphorePermit>);

struct OffloadedApply {
    state: TreeState,
    result: Result<Applied, UpdateError>,
    update: TreeUpdate,
    permit: Option<OwnedSemaphorePermit>,
}
/// Snapshot chunk limits (ADR-0014 section 4.6).
const SNAPSHOT_CHUNK_NODES: usize = 256;
const SNAPSHOT_CHUNK_BYTES: usize = 512 * 1024;
const OUTBOX_BYTE_CAP: usize = 32 * 1024 * 1024;
/// Announcement retries after `Deduplicated` / transient registrar errors (ADR-0014 section 8.2).
const ANNOUNCE_RETRY_MIN: Duration = Duration::from_millis(10);
const ANNOUNCE_RETRY_MAX: Duration = Duration::from_millis(200);
const ANNOUNCE_RETRY_WINDOW: Duration = Duration::from_secs(30);
const ANNOUNCE_DEADLINE: Duration = Duration::from_secs(2);

/// Context shared by all sessions of one connector run.
#[derive(Clone)]
pub(crate) struct SessionCtx {
    pub registry: AppRegistrar,
    pub clock: Clock,
    pub shutdown: CancellationToken,
    pub state: AccessKitState,
    pub limits: Limits,
}

/// Run one accepted connection task to completion and account the close.
pub(crate) async fn run_session(accepted: Accepted, ctx: SessionCtx) {
    ctx.state.bump_connections();
    let reason = run_session_inner(accepted, ctx.clone()).await;
    tracing::debug!(reason = reason.as_str(), "accesskit session closed");
    ctx.state.bump_session_closed(reason);
}

async fn run_session_inner(accepted: Accepted, ctx: SessionCtx) -> CloseReason {
    let (peer, hello, io, pending) = match handshake(accepted, &ctx).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let base_info = build_app_info(hello.toolkit.as_deref(), hello.app_name.as_deref(), &peer);
    let identity = api_identity(&peer);
    let serial = ctx.state.next_session_serial();
    let scope = ScopeKey(Arc::from(format!("accesskit:{serial}")));
    let port = match announce_with_retry(&ctx, &scope, &base_info, identity).await {
        Ok(port) => port,
        Err(r) => {
            let mut io = io;
            io.shutdown().await;
            return r;
        }
    };
    let app = port.app;
    let final_info = with_app_root(base_info.clone(), app);
    let app_name: Arc<str> = final_info.app_name.clone();
    let pid = final_info.pid.unwrap_or(0);
    send_lifecycle(&port, AppLifecycle::Appeared(final_info)).await;
    send_lifecycle(&port, AppLifecycle::Ready).await;
    let mut session = Session {
        io,
        port,
        requests: closed_receiver(),
        app,
        base_info,
        app_name,
        pid,
        state: TreeState::new(),
        guard: SessionGuard::new(),
        limits: ctx.limits.clone(),
        counters: ctx.state.clone(),
        registry: ctx.registry.clone(),
        outbox: Outbox::new(ctx.limits.max_tree_nodes),
        live_locals: BTreeSet::from([APP_ROOT_LOCAL]),
        deferred_requests: VecDeque::new(),
        deferred_inbound: VecDeque::new(),
        apply_task: None,
        apply_text_base: HashMap::new(),
        shutdown: ctx.shutdown.clone(),
        actions_closed: false,
    };
    let requests = std::mem::replace(&mut session.port.requests, closed_receiver());
    session.requests = requests;
    // Pre-Hello updates were valid frames; apply them now (after registration).
    if !pending.is_empty() {
        let mut emit = BatchEmit::new();
        let mut text_base = HashMap::new();
        let mut failure = None;
        for (update, permit) in pending {
            if let Err(r) = session.apply_update(&update, &mut emit, &mut text_base) {
                failure = Some(r);
                break;
            }
            drop(permit);
        }
        session.emit_batch(emit, &mut text_base);
        if let Some(r) = failure {
            session.finish(r).await;
            return r;
        }
    }
    let mut reason = session.event_loop().await;
    // Preemption (ADR-0014 section 8.2): the core closed our port because a preferred source
    // took the app. Keep the tree in memory and retry with backoff while the session lives.
    while reason == CloseReason::CoreRetired && !ctx.shutdown.is_cancelled() {
        match session.reattach(&ctx, &scope, identity).await {
            Ok(()) => reason = session.event_loop().await,
            Err(r) => {
                reason = r;
                break;
            }
        }
    }
    session.finish(reason).await;
    reason
}

fn api_identity(peer: &PeerIdentity) -> AppIdentity {
    AppIdentity {
        process: peer.process.map(|p| ApiProcessIdentity {
            pid: p.pid,
            start: p.start,
        }),
        // AccessKit does not detect private windows in 0.5; web apps are refused fail-closed.
        caps: ConnectorCaps::empty(),
    }
}

async fn announce_with_retry(
    ctx: &SessionCtx,
    scope: &ScopeKey,
    info: &AppInfo,
    identity: AppIdentity,
) -> Result<AppPort, CloseReason> {
    let started = Instant::now();
    let mut backoff = ANNOUNCE_RETRY_MIN;
    loop {
        if ctx.shutdown.is_cancelled() {
            return Err(CloseReason::Shutdown);
        }
        let deadline = Deadline::after(&ctx.clock, ANNOUNCE_DEADLINE);
        match ctx
            .registry
            .announce(scope.clone(), info.clone(), identity, deadline)
            .await
        {
            Ok(port) => return Ok(port),
            Err(RegistrarError::Refused { reason }) => {
                tracing::debug!(%reason, "accesskit announcement refused");
                return Err(CloseReason::AnnounceFailed);
            }
            Err(RegistrarError::Duplicate) => {
                tracing::debug!("accesskit announcement duplicate");
                return Err(CloseReason::AnnounceFailed);
            }
            Err(RegistrarError::Closed) => {
                return Err(if ctx.shutdown.is_cancelled() {
                    CloseReason::Shutdown
                } else {
                    CloseReason::AnnounceFailed
                });
            }
            Err(RegistrarError::Deduplicated { preferred }) => {
                tracing::debug!(
                    preferred = ?preferred,
                    "application owned by the preferred connector; retrying"
                );
            }
            Err(RegistrarError::Timeout | RegistrarError::Full) => {
                tracing::debug!("accesskit announcement transient failure; retrying");
            }
        }
        ctx.state.bump_announce_retry();
        if started.elapsed() >= ANNOUNCE_RETRY_WINDOW {
            return Err(CloseReason::AnnounceFailed);
        }
        let sleep = tokio::time::sleep(backoff);
        tokio::select! {
            biased;
            () = ctx.shutdown.cancelled() => return Err(CloseReason::Shutdown),
            () = sleep => {}
        }
        backoff = (backoff * 2).min(ANNOUNCE_RETRY_MAX);
    }
}

struct Session {
    io: SessionIo,
    port: AppPort,
    requests: mpsc::Receiver<BackendRequest>,
    app: AppId,
    base_info: AppInfo,
    app_name: Arc<str>,
    pid: u32,
    state: TreeState,
    guard: SessionGuard,
    limits: Limits,
    counters: AccessKitState,
    registry: AppRegistrar,
    outbox: Outbox,
    live_locals: BTreeSet<LocalId>,
    deferred_requests: VecDeque<BackendRequest>,
    deferred_inbound: VecDeque<Inbound>,
    apply_task: Option<tokio::task::JoinHandle<OffloadedApply>>,
    apply_text_base: HashMap<LocalId, String>,
    shutdown: CancellationToken,
    actions_closed: bool,
}

fn closed_receiver() -> mpsc::Receiver<BackendRequest> {
    let (_tx, rx) = mpsc::channel(1);
    rx
}

async fn send_lifecycle(port: &AppPort, ev: AppLifecycle) {
    for _ in 0..20 {
        match port.lifecycle(ev.clone()) {
            Ok(()) | Err(PortError::Closed) => return,
            Err(PortError::Full) => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    }
}

async fn send_gone(port: &AppPort) {
    for _ in 0..20 {
        match port.lifecycle(AppLifecycle::Gone) {
            Ok(()) | Err(PortError::Closed) => return,
            Err(PortError::Full) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
}

async fn handshake(
    accepted: Accepted,
    ctx: &SessionCtx,
) -> Result<
    (
        crate::identity::PeerIdentity,
        Hello,
        SessionIo,
        VecDeque<PendingUpdate>,
    ),
    CloseReason,
> {
    let (peer, mut io) = match accepted {
        Accepted::Channel(ch) => {
            let token = ctx.shutdown.child_token();
            (ch.peer, SessionIo::channel(ch.frames, ch.actions, token))
        }
        Accepted::Unix { stream, cred } => {
            let peer = resolve_unix_peer(cred).await;
            let token = ctx.shutdown.child_token();
            let io = SessionIo::unix(stream, token, ctx.limits.clone(), &ctx.state);
            (peer, io)
        }
    };
    let deadline = tokio::time::Instant::from_std(Instant::now() + HELLO_DEADLINE);
    let mut pending: VecDeque<PendingUpdate> = VecDeque::new();
    let mut pending_bytes = 0usize;
    let mut pending_nodes = 0usize;
    let hello;
    loop {
        let item = tokio::select! {
            biased;
            () = ctx.shutdown.cancelled() => {
                io.shutdown().await;
                return Err(CloseReason::Shutdown);
            }
            res = timeout_at(deadline, io.frames.recv()) => match res {
                Ok(Some(item)) => item,
                Ok(None) => {
                    io.shutdown().await;
                    return Err(CloseReason::Eof);
                }
                Err(_) => {
                    ctx.state.bump_protocol_error();
                    io.shutdown().await;
                    return Err(CloseReason::HelloTimeout);
                }
            }
        };
        match item {
            Inbound::Closed => {
                io.shutdown().await;
                return Err(CloseReason::Eof);
            }
            Inbound::ProtocolError(e) | Inbound::InvalidUpdate(e) => {
                ctx.state.bump_protocol_error();
                io.shutdown().await;
                return Err(protocol_reason(e));
            }
            Inbound::Frame(ChannelFrame::Close(_))
            | Inbound::Raw(RawPacket {
                kind: FrameKind::Close,
                ..
            }) => {
                io.shutdown().await;
                return Err(CloseReason::PeerClose);
            }
            Inbound::Frame(ChannelFrame::Hello(h)) => {
                if h.protocol != u32::from(CONTRACT_VERSION) {
                    ctx.state.bump_protocol_error();
                    io.shutdown().await;
                    return Err(CloseReason::HelloInvalid);
                }
                hello = h;
                break;
            }
            Inbound::Frame(ChannelFrame::Update(u)) => {
                if push_pre_hello(
                    &mut pending,
                    &mut pending_bytes,
                    &mut pending_nodes,
                    *u,
                    0,
                    None,
                    ctx,
                )
                .is_err()
                {
                    ctx.state.bump_protocol_error();
                    io.shutdown().await;
                    return Err(CloseReason::Overflow);
                }
            }
            Inbound::Update {
                update,
                raw_len,
                permit,
            } => {
                if push_pre_hello(
                    &mut pending,
                    &mut pending_bytes,
                    &mut pending_nodes,
                    *update,
                    raw_len,
                    permit,
                    ctx,
                )
                .is_err()
                {
                    ctx.state.bump_protocol_error();
                    io.shutdown().await;
                    return Err(CloseReason::Overflow);
                }
            }
            Inbound::Raw(packet) => match packet.kind {
                FrameKind::Hello => match decode_hello(&packet.payload) {
                    Ok(h) => {
                        hello = h;
                        break;
                    }
                    Err(e) => {
                        ctx.state.bump_protocol_error();
                        io.shutdown().await;
                        return Err(protocol_reason(e));
                    }
                },
                FrameKind::Update => {
                    // Pre-Hello: enforce byte/node caps before decoding (M-2).
                    if packet.payload.len() > MAX_PRE_HELLO_BYTES {
                        ctx.state.bump_protocol_error();
                        io.shutdown().await;
                        return Err(CloseReason::Overflow);
                    }
                    let mut pre_limits = ctx.limits.clone();
                    pre_limits.max_update_nodes =
                        pre_limits.max_update_nodes.min(MAX_PRE_HELLO_NODES);
                    pre_limits.max_tree_nodes = pre_limits.max_tree_nodes.min(MAX_PRE_HELLO_NODES);
                    match decode_update(&packet.payload, &pre_limits) {
                        Ok(u) => {
                            let raw_len = packet.payload.len();
                            if push_pre_hello(
                                &mut pending,
                                &mut pending_bytes,
                                &mut pending_nodes,
                                u,
                                raw_len,
                                packet.permit,
                                ctx,
                            )
                            .is_err()
                            {
                                ctx.state.bump_protocol_error();
                                io.shutdown().await;
                                return Err(CloseReason::Overflow);
                            }
                        }
                        Err(e) => {
                            ctx.state.bump_protocol_error();
                            io.shutdown().await;
                            return Err(protocol_reason(e));
                        }
                    }
                }
                FrameKind::Close => {
                    let ok = decode_close(&packet.payload).is_ok();
                    if ok {
                        io.shutdown().await;
                        return Err(CloseReason::PeerClose);
                    }
                    ctx.state.bump_protocol_error();
                    io.shutdown().await;
                    return Err(CloseReason::ProtocolError);
                }
                FrameKind::Action => {
                    ctx.state.bump_protocol_error();
                    io.shutdown().await;
                    return Err(CloseReason::ProtocolError);
                }
            },
        }
    }
    Ok((peer, hello, io, pending))
}

fn push_pre_hello(
    pending: &mut VecDeque<PendingUpdate>,
    pending_bytes: &mut usize,
    pending_nodes: &mut usize,
    update: TreeUpdate,
    raw_len: usize,
    permit: Option<OwnedSemaphorePermit>,
    ctx: &SessionCtx,
) -> Result<(), ()> {
    if pending.len() >= MAX_PRE_HELLO_UPDATES {
        return Err(());
    }
    let max_nodes = ctx.limits.max_update_nodes.min(MAX_PRE_HELLO_NODES);
    let nodes = update.nodes.len();
    if nodes > max_nodes
        || pending_nodes.saturating_add(nodes) > max_nodes
        || raw_len > MAX_PRE_HELLO_BYTES
        || pending_bytes.saturating_add(raw_len) > MAX_PRE_HELLO_BYTES
    {
        return Err(());
    }
    *pending_bytes = pending_bytes.saturating_add(raw_len);
    *pending_nodes = pending_nodes.saturating_add(nodes);
    pending.push_back((update, permit));
    Ok(())
}

fn protocol_reason(e: ProtocolError) -> CloseReason {
    match e {
        ProtocolError::UnsupportedVersion | ProtocolError::UnsupportedProtocol => {
            CloseReason::UnsupportedVersion
        }
        ProtocolError::UnknownKind => CloseReason::UnknownKind,
        ProtocolError::BadFlags => CloseReason::BadFlags,
        ProtocolError::FrameTooLarge | ProtocolError::HelloTooLarge => CloseReason::Oversize,
        ProtocolError::Truncated => CloseReason::Truncated,
        ProtocolError::BadMagic
        | ProtocolError::MalformedJson
        | ProtocolError::InvalidField
        | ProtocolError::TooManyNodes => CloseReason::ProtocolError,
    }
}

/// One coalesced batch of events plus the touched nodes whose final snapshots are sent.
struct BatchEmit {
    events: EventBatch,
    touched: std::collections::BTreeSet<LocalId>,
}

impl BatchEmit {
    fn new() -> BatchEmit {
        BatchEmit {
            events: EventBatch::new(),
            touched: std::collections::BTreeSet::new(),
        }
    }

    fn touch(&mut self, local: LocalId) {
        self.touched.insert(local);
    }

    fn push_derived(&mut self, ev: DerivedEvent) {
        match ev {
            DerivedEvent::TreeAdded { .. } | DerivedEvent::TreeRemoved { .. } => {
                self.touch(APP_ROOT_LOCAL);
                self.events.push(PendingEvent::Children(APP_ROOT_LOCAL));
            }
            DerivedEvent::FocusChanged { tree: _, node } => {
                if let Some(node) = node {
                    self.events.push(PendingEvent::Focus(node));
                }
            }
            DerivedEvent::PropertiesChanged { node, mask } => {
                self.touch(node);
                self.events.push(PendingEvent::Props(node, mask));
            }
            DerivedEvent::ChildrenChanged { node } => {
                self.touch(node);
                self.events.push(PendingEvent::Children(node));
            }
            DerivedEvent::NodeRemoved { node } => {
                self.touched.remove(&node);
                self.events.push(PendingEvent::Removed(node));
            }
            DerivedEvent::TextChanged { node, delta } => {
                self.touch(node);
                self.events.push(PendingEvent::Text {
                    node,
                    fallback: Some(delta),
                });
            }
            DerivedEvent::CaretMoved { node, offset } => {
                self.touch(node);
                self.events.push(PendingEvent::Caret(node, offset));
            }
            DerivedEvent::SelectionChanged { node } => {
                self.touch(node);
                self.events.push(PendingEvent::Selection(node));
            }
            DerivedEvent::Announcement {
                node,
                text,
                politeness,
            } => {
                self.events.push(PendingEvent::Announcement(
                    node,
                    Arc::from(text),
                    politeness,
                ));
            }
        }
    }
}

enum PendingEvent {
    Focus(LocalId),
    Props(LocalId, gorca_model::PropMask),
    Children(LocalId),
    Removed(LocalId),
    Text {
        node: LocalId,
        fallback: Option<TextDiff>,
    },
    Caret(LocalId, u32),
    Selection(LocalId),
    Announcement(LocalId, Arc<str>, Politeness),
}

/// Ordered event coalescer: focus events are never merged, non-focus events merge into their
/// first slot per `(node, kind)` (newest value/mask wins).
struct EventBatch {
    items: Vec<PendingEvent>,
    index: HashMap<(u8, LocalId), usize>,
}

impl EventBatch {
    fn new() -> EventBatch {
        EventBatch {
            items: Vec::new(),
            index: HashMap::new(),
        }
    }

    fn push(&mut self, ev: PendingEvent) {
        match ev {
            PendingEvent::Focus(node) => self.items.push(PendingEvent::Focus(node)),
            PendingEvent::Props(node, mask) => {
                if let Some(&i) = self.index.get(&(1, node)) {
                    if let Some(PendingEvent::Props(_, old)) = self.items.get_mut(i) {
                        *old |= mask;
                    }
                } else {
                    self.index.insert((1, node), self.items.len());
                    self.items.push(PendingEvent::Props(node, mask));
                }
            }
            PendingEvent::Children(node) => {
                if !self.index.contains_key(&(2, node)) {
                    self.index.insert((2, node), self.items.len());
                    self.items.push(PendingEvent::Children(node));
                }
            }
            PendingEvent::Removed(node) => {
                if !self.index.contains_key(&(3, node)) {
                    self.index.insert((3, node), self.items.len());
                    self.items.push(PendingEvent::Removed(node));
                }
            }
            PendingEvent::Text { node, fallback } => {
                if !self.index.contains_key(&(4, node)) {
                    self.index.insert((4, node), self.items.len());
                    self.items.push(PendingEvent::Text { node, fallback });
                }
            }
            PendingEvent::Caret(node, offset) => {
                if let Some(&i) = self.index.get(&(5, node)) {
                    if let Some(PendingEvent::Caret(_, old)) = self.items.get_mut(i) {
                        *old = offset;
                    }
                } else {
                    self.index.insert((5, node), self.items.len());
                    self.items.push(PendingEvent::Caret(node, offset));
                }
            }
            PendingEvent::Selection(node) => {
                if !self.index.contains_key(&(6, node)) {
                    self.index.insert((6, node), self.items.len());
                    self.items.push(PendingEvent::Selection(node));
                }
            }
            PendingEvent::Announcement(node, text, politeness) => {
                if let Some(&i) = self.index.get(&(7, node)) {
                    if let Some(PendingEvent::Announcement(_, t, p)) = self.items.get_mut(i) {
                        *t = text;
                        *p = politeness;
                    }
                } else {
                    self.index.insert((7, node), self.items.len());
                    self.items
                        .push(PendingEvent::Announcement(node, text, politeness));
                }
            }
        }
    }
}

fn model_delta(diff: TextDiff) -> TextDelta {
    match diff {
        TextDiff::Insert { offset, text } => {
            let len = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
            TextDelta::Insert {
                offset,
                len,
                text: Some(LazyText {
                    msg: Arc::from(text.into_bytes()),
                    field: 0,
                }),
            }
        }
        TextDiff::Delete { offset, len } => TextDelta::Delete {
            offset,
            len,
            text: None,
        },
        TextDiff::Replace { .. } => TextDelta::Replaced { text: None },
    }
}

struct Outbox {
    dirty: std::collections::BTreeMap<LocalId, (Arc<gorca_model::NodeSnapshot>, usize)>,
    bytes: usize,
    cap_nodes: usize,
    resync: bool,
    retry: bool,
    pub core_closed: bool,
}

impl Outbox {
    fn new(cap_nodes: usize) -> Outbox {
        Outbox {
            dirty: std::collections::BTreeMap::new(),
            bytes: 0,
            cap_nodes,
            resync: false,
            retry: false,
            core_closed: false,
        }
    }

    fn remove(&mut self, local: LocalId) {
        if let Some((_, sz)) = self.dirty.remove(&local) {
            self.bytes = self.bytes.saturating_sub(sz);
        }
    }

    fn enqueue(
        &mut self,
        local: LocalId,
        snap: Arc<gorca_model::NodeSnapshot>,
        counters: &AccessKitState,
    ) {
        let sz = approx_snapshot_bytes(&snap);
        if let Some((_, old)) = self.dirty.insert(local, (snap, sz)) {
            self.bytes = self.bytes.saturating_sub(old);
        }
        self.bytes = self.bytes.saturating_add(sz);
        if self.dirty.len() > self.cap_nodes || self.bytes > OUTBOX_BYTE_CAP {
            self.dirty.clear();
            self.bytes = 0;
            if !self.resync {
                self.resync = true;
                counters.bump_resync_marked();
            }
        }
    }

    fn has_pending(&self) -> bool {
        !self.dirty.is_empty() || self.retry
    }

    fn flush(&mut self, port: &AppPort, counters: &AccessKitState) {
        let mut retry = false;
        let mut closed = false;
        while !self.dirty.is_empty() {
            let mut keys = Vec::new();
            let mut nodes = Vec::new();
            let mut chunk_bytes = 0usize;
            for (&key, (snap, sz)) in &self.dirty {
                if keys.len() >= SNAPSHOT_CHUNK_NODES {
                    break;
                }
                if !keys.is_empty() && chunk_bytes.saturating_add(*sz) > SNAPSHOT_CHUNK_BYTES {
                    break;
                }
                keys.push(key);
                nodes.push(Arc::clone(snap));
                chunk_bytes = chunk_bytes.saturating_add(*sz);
            }
            if nodes.is_empty() {
                break;
            }
            match port.push_snapshot(SnapshotBatch {
                nodes,
                truncated: false,
            }) {
                Ok(()) => {
                    for key in keys {
                        self.remove(key);
                    }
                }
                Err(PortError::Full) => {
                    retry = true;
                    break;
                }
                Err(PortError::Closed) => {
                    closed = true;
                    break;
                }
            }
        }
        if retry {
            counters.bump_snapshot_retry();
        }
        self.retry = retry;
        self.core_closed = closed;
    }
}

impl Session {
    async fn event_loop(&mut self) -> CloseReason {
        loop {
            if self.apply_task.is_none()
                && let Some(first) = self.deferred_inbound.pop_front()
            {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.dispatch_inbound(first)
                }));
                match result {
                    Ok(Ok(())) => {
                        if self.outbox.core_closed {
                            return CloseReason::CoreRetired;
                        }
                        continue;
                    }
                    Ok(Err(reason)) => return reason,
                    Err(_) => {
                        self.counters.bump_session_panic();
                        return CloseReason::Panic;
                    }
                }
            }
            let retry_pending = self.outbox.has_pending();
            let has_deferred = !self.deferred_requests.is_empty();
            let has_apply = self.apply_task.is_some();
            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => return CloseReason::Shutdown,
                joined = async {
                    match self.apply_task.as_mut() {
                        Some(handle) => handle.await,
                        None => std::future::pending().await,
                    }
                }, if has_apply => {
                    self.apply_task = None;
                    let Ok(joined) = joined else {
                        self.counters.bump_session_panic();
                        return CloseReason::Panic;
                    };
                    self.state = joined.state;
                    drop(joined.permit);
                    let mut emit = BatchEmit::new();
                    let mut text_base = std::mem::take(&mut self.apply_text_base);
                    match self.finish_apply(&joined.update, joined.result, &mut emit) {
                        Ok(()) => self.emit_batch(emit, &mut text_base),
                        Err(reason) => return reason,
                    }
                }
                () = std::future::ready(()), if has_deferred => {
                    let n = self.deferred_requests.len().min(MAX_REQUEST_BATCH);
                    let batch: Vec<BackendRequest> = self.deferred_requests.drain(..n).collect();
                    let frames_pending = !self.io.frames.is_empty();
                    let deadline = Instant::now() + TICK_BUDGET;
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.handle_requests(batch, frames_pending, deadline)
                    }));
                    if let Ok(leftover) = result {

                        for r in leftover.into_iter().rev() {

                            self.deferred_requests.push_front(r);

                        }

                    } else {

                        self.counters.bump_session_panic();

                        return CloseReason::Panic;

                    }
                }
                req = self.requests.recv() => {
                    match req {
                        Some(first) => {
                            let mut batch = vec![first];
                            while batch.len() < MAX_REQUEST_BATCH {
                                match self.requests.try_recv() {
                                    Ok(r) => batch.push(r),
                                    Err(_) => break,
                                }
                            }
                            let frames_pending = !self.io.frames.is_empty();
                            let deadline = Instant::now() + TICK_BUDGET;
                            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                self.handle_requests(batch, frames_pending, deadline)
                            }));
                            if let Ok(leftover) = result {

                                for r in leftover.into_iter().rev() {

                                    self.deferred_requests.push_front(r);

                                }

                            } else {

                                self.counters.bump_session_panic();

                                return CloseReason::Panic;

                            }
                        }
                        None => return CloseReason::CoreRetired,
                    }
                }
                item = self.io.frames.recv(), if self.apply_task.is_none() => {
                    let Some(first) = item else {
                        return CloseReason::Eof;
                    };
                    if self.is_large_inbound(&first) {
                        match self.dispatch_inbound(first) {
                            Ok(()) => {}
                            Err(reason) => return reason,
                        }
                    } else {
                        let mut items = vec![first];
                        let tick_end = Instant::now() + TICK_BUDGET;
                        while items.len() < MAX_BATCH_FRAMES && Instant::now() < tick_end {
                            match self.io.frames.try_recv() {
                                Ok(next) => {
                                    if self.is_large_inbound(&next) {
                                        self.deferred_inbound.push_back(next);
                                        break;
                                    }
                                    items.push(next);
                                }
                                Err(_) => break,
                            }
                        }
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            self.process_inbounds(items)
                        }));
                        match result {
                            Ok(Ok(())) => {}
                            Ok(Err(reason)) => return reason,
                            Err(_) => {
                                self.counters.bump_session_panic();
                                return CloseReason::Panic;
                            }
                        }
                    }
                }
                () = tokio::time::sleep(Duration::from_millis(10)), if retry_pending => {
                    self.outbox.flush(&self.port, &self.counters);
                    if self.outbox.core_closed {
                        return CloseReason::CoreRetired;
                    }
                }
            }
            if self.outbox.core_closed {
                return CloseReason::CoreRetired;
            }
            if self.outbox.has_pending() && !self.outbox.retry {
                self.outbox.flush(&self.port, &self.counters);
                if self.outbox.core_closed {
                    return CloseReason::CoreRetired;
                }
            }
        }
    }

    fn process_inbounds(&mut self, items: Vec<Inbound>) -> Result<(), CloseReason> {
        let mut emit = BatchEmit::new();
        let mut text_base: HashMap<LocalId, String> = HashMap::new();
        let mut result = Ok(());
        for inbound in items {
            if result.is_err() {
                break;
            }
            match inbound {
                Inbound::Closed => result = Err(CloseReason::Eof),
                Inbound::ProtocolError(e) => {
                    self.counters.bump_protocol_error();
                    result = Err(protocol_reason(e));
                }
                Inbound::InvalidUpdate(_) => {
                    self.counters.bump_protocol_error();
                    self.counters.bump_updates_invalid();
                    let decision = self.guard.on_error(&TreeUpdate::default());
                    if decision == SessionDecision::Close {
                        result = Err(CloseReason::InvalidUpdates);
                    }
                }
                Inbound::Frame(ChannelFrame::Hello(_))
                | Inbound::Raw(RawPacket {
                    kind: FrameKind::Hello,
                    ..
                }) => {
                    self.counters.bump_protocol_error();
                    result = Err(CloseReason::HelloInvalid);
                }
                Inbound::Frame(ChannelFrame::Close(_)) => result = Err(CloseReason::PeerClose),
                Inbound::Raw(RawPacket {
                    kind: FrameKind::Close,
                    payload,
                    ..
                }) => {
                    if decode_close(&payload).is_ok() {
                        result = Err(CloseReason::PeerClose);
                    } else {
                        self.counters.bump_protocol_error();
                        result = Err(CloseReason::ProtocolError);
                    }
                }
                Inbound::Raw(RawPacket {
                    kind: FrameKind::Action,
                    ..
                }) => {
                    self.counters.bump_protocol_error();
                    result = Err(CloseReason::ProtocolError);
                }
                Inbound::Frame(ChannelFrame::Update(u)) => {
                    if let Err(r) = self.apply_update(&u, &mut emit, &mut text_base) {
                        result = Err(r);
                    }
                }
                Inbound::Update {
                    update,
                    raw_len: _,
                    permit,
                } => {
                    if let Err(r) = self.apply_update(&update, &mut emit, &mut text_base) {
                        result = Err(r);
                    }
                    drop(permit);
                }
                Inbound::Raw(RawPacket {
                    kind: FrameKind::Update,
                    payload,
                    permit,
                }) => {
                    if let Ok(update) = decode_update(&payload, &self.limits) {
                        if let Err(r) = self.apply_update(&update, &mut emit, &mut text_base) {
                            result = Err(r);
                        }
                    } else {
                        self.counters.bump_protocol_error();
                        self.counters.bump_updates_invalid();
                        let decision = self.guard.on_error(&TreeUpdate::default());
                        if decision == SessionDecision::Close {
                            result = Err(CloseReason::InvalidUpdates);
                        }
                    }
                    drop(permit);
                }
            }
        }
        self.emit_batch(emit, &mut text_base);
        result
    }

    fn is_large_update(&self, update: &TreeUpdate) -> bool {
        if update.nodes.len() > LARGE_UPDATE_NODES {
            return true;
        }
        if self.state.node_count_total() <= LARGE_TREE_NODES {
            return false;
        }
        if update.tree.as_ref().is_some_and(|t| t.full) || !update.removed.is_empty() {
            return true;
        }
        let tree = update
            .tree
            .as_ref()
            .map(|t| t.id)
            .or_else(|| self.state.active_tree());
        let Some(tree) = tree else {
            return true;
        };
        if let Some(raw) = &update.tree
            && let Some(prev) = self.state.tree_info(tree)
            && raw.root != prev.root
        {
            return true;
        }
        for n in &update.nodes {
            let Some(view) = self.state.node(tree, n.id) else {
                return true;
            };
            if view.children != n.children.as_slice() {
                return true;
            }
        }
        false
    }

    fn is_large_inbound(&self, inbound: &Inbound) -> bool {
        match inbound {
            Inbound::Update { update, .. } | Inbound::Frame(ChannelFrame::Update(update)) => {
                self.is_large_update(update)
            }
            Inbound::Raw(RawPacket {
                kind: FrameKind::Update,
                payload,
                ..
            }) => payload.len() > 16 * 1024,
            _ => false,
        }
    }

    fn dispatch_inbound(&mut self, inbound: Inbound) -> Result<(), CloseReason> {
        if self.is_large_inbound(&inbound) {
            match inbound {
                Inbound::Update { update, permit, .. } => self.begin_large_apply(*update, permit),
                Inbound::Frame(ChannelFrame::Update(update)) => {
                    self.begin_large_apply(*update, None)
                }
                Inbound::Raw(RawPacket {
                    kind: FrameKind::Update,
                    payload,
                    permit,
                }) => match decode_update(&payload, &self.limits) {
                    Ok(update) => self.begin_large_apply(update, permit),
                    Err(e) => {
                        self.counters.bump_protocol_error();
                        let _ = self.guard.on_error(&TreeUpdate::default());
                        Err(protocol_reason(e))
                    }
                },
                other => self.process_inbounds(vec![other]),
            }
        } else {
            self.process_inbounds(vec![inbound])
        }
    }

    fn begin_large_apply(
        &mut self,
        update: TreeUpdate,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<(), CloseReason> {
        if let Some(t) = &update.tree
            && let Some(toolkit) = &t.toolkit
            && web_engine_of_toolkit(Some(toolkit.as_str())) != gorca_model::WebEngine::None
        {
            return Err(CloseReason::WebAppRefused);
        }
        match self.guard.admit(&update) {
            SessionDecision::Apply => {}
            SessionDecision::DropResync => {
                self.counters.bump_dropped_stale();
                drop(permit);
                return Ok(());
            }
            SessionDecision::Close => return Err(CloseReason::InvalidUpdates),
        }
        let mut text_base = HashMap::new();
        let target_tree = update
            .tree
            .as_ref()
            .map(|t| t.id)
            .or_else(|| self.state.active_tree());
        if let Some(tree) = target_tree {
            for node in &update.nodes {
                if node.text.is_none() {
                    continue;
                }
                let Some(local) = self.state.local_of(tree, node.id) else {
                    continue;
                };
                if text_base.contains_key(&local) {
                    continue;
                }
                if let Some(view) = self.state.node_by_local(local)
                    && let Some(text) = view.text
                {
                    text_base.insert(local, text.value.clone());
                }
            }
        }
        self.apply_text_base = text_base;
        let limits = self.limits.clone();
        let mut state = std::mem::replace(&mut self.state, TreeState::new());
        let handle = tokio::task::spawn_blocking(move || {
            let result = state.apply_budgeted(&update, &limits, LARGE_UPDATE_BUDGET);
            OffloadedApply {
                state,
                result,
                update,
                permit,
            }
        });
        self.apply_task = Some(handle);
        Ok(())
    }

    fn finish_apply(
        &mut self,
        update: &TreeUpdate,
        result: Result<Applied, UpdateError>,
        emit: &mut BatchEmit,
    ) -> Result<(), CloseReason> {
        match result {
            Ok(applied) => {
                self.guard.on_success(update);
                self.counters.bump_updates_applied();
                self.counters.add_apply_stats(applied.stats);
                self.counters.set_nodes_live(self.state.node_count_total());
                self.record_applied(applied, emit);
                Ok(())
            }
            Err(UpdateError::WorkBudgetExceeded) => {
                self.counters.bump_updates_budget_exceeded();
                Err(CloseReason::Overflow)
            }
            Err(_e) => {
                self.counters.bump_updates_invalid();
                self.counters.bump_protocol_error();
                let decision = self.guard.on_error(update);
                if decision == SessionDecision::Close {
                    Err(CloseReason::InvalidUpdates)
                } else {
                    Ok(())
                }
            }
        }
    }

    fn apply_update(
        &mut self,
        update: &TreeUpdate,
        emit: &mut BatchEmit,
        text_base: &mut HashMap<LocalId, String>,
    ) -> Result<(), CloseReason> {
        // S-3 / X-10: a TreeInfo web-engine claim is refused fail-closed even when the Hello
        // claim omitted/looked native (AccessKit has no private-window detection in 0.5).
        if let Some(t) = &update.tree
            && let Some(toolkit) = &t.toolkit
            && web_engine_of_toolkit(Some(toolkit.as_str())) != gorca_model::WebEngine::None
        {
            return Err(CloseReason::WebAppRefused);
        }
        match self.guard.admit(update) {
            SessionDecision::Apply => {}
            SessionDecision::DropResync => {
                self.counters.bump_dropped_stale();
                return Ok(());
            }
            SessionDecision::Close => return Err(CloseReason::InvalidUpdates),
        }
        let target_tree = update
            .tree
            .as_ref()
            .map(|t| t.id)
            .or_else(|| self.state.active_tree());
        let mut added_base: Vec<LocalId> = Vec::new();
        if let Some(tree) = target_tree {
            for node in &update.nodes {
                if node.text.is_none() {
                    continue;
                }
                let Some(local) = self.state.local_of(tree, node.id) else {
                    continue;
                };
                if text_base.contains_key(&local) {
                    continue;
                }
                if let Some(view) = self.state.node_by_local(local)
                    && let Some(text) = view.text
                {
                    text_base.insert(local, text.value.clone());
                    added_base.push(local);
                }
            }
        }
        let result = self.state.apply_budgeted(update, &self.limits, TICK_BUDGET);
        if result.is_err() {
            for local in added_base {
                text_base.remove(&local);
            }
        }
        self.finish_apply(update, result, emit)
    }

    fn record_applied(&mut self, applied: Applied, emit: &mut BatchEmit) {
        for change in &applied.nodes {
            self.live_locals.insert(change.local);
            emit.touch(change.local);
        }
        for removed in &applied.removed {
            self.live_locals.remove(&removed.local);
            emit.touched.remove(&removed.local);
        }
        for ev in applied.events {
            emit.push_derived(ev);
        }
        // Keep live count accurate after removals.
        self.counters.set_nodes_live(self.state.node_count_total());
    }

    fn emit_batch(&mut self, emit: BatchEmit, text_base: &mut HashMap<LocalId, String>) {
        let BatchEmit { events, touched } = emit;
        for ev in events.items {
            match ev {
                PendingEvent::Focus(local) => {
                    self.push_event(NodeEvent::FocusChanged {
                        node: self.key(local),
                    });
                }
                PendingEvent::Props(local, mask) => {
                    self.push_event(NodeEvent::PropertiesChanged {
                        node: self.key(local),
                        mask,
                    });
                }
                PendingEvent::Children(local) => {
                    self.push_event(NodeEvent::ChildrenChanged {
                        node: self.key(local),
                    });
                }
                PendingEvent::Removed(local) => {
                    self.outbox.remove(local);
                    self.push_event(NodeEvent::NodeRemoved {
                        node: self.key(local),
                    });
                }
                PendingEvent::Text { node, fallback } => {
                    let final_text = self
                        .state
                        .node_by_local(node)
                        .and_then(|v| v.text.map(|t| t.value.clone()));
                    if let Some(new_text) = final_text {
                        if let Some(old) = text_base.get(&node) {
                            if let Some(diff) = diff_text(old, &new_text) {
                                self.push_event(NodeEvent::TextChanged {
                                    node: self.key(node),
                                    delta: model_delta(diff),
                                });
                            }
                        } else if let Some(diff) = fallback {
                            self.push_event(NodeEvent::TextChanged {
                                node: self.key(node),
                                delta: model_delta(diff),
                            });
                        }
                    }
                }
                PendingEvent::Caret(node, offset) => {
                    self.push_event(NodeEvent::CaretMoved {
                        node: self.key(node),
                        offset,
                        origin: CaretOrigin::Unknown,
                    });
                }
                PendingEvent::Selection(node) => {
                    self.push_event(NodeEvent::SelectionChanged {
                        node: self.key(node),
                    });
                }
                PendingEvent::Announcement(node, text, politeness) => {
                    // Defense in depth: the normaliser already withholds secret live-region
                    // targets; never forward text derived from a secret subtree.
                    if self.state.is_secret_local(node) {
                        self.counters.bump_announcements_withheld();
                        continue;
                    }
                    self.push_event(NodeEvent::Announcement {
                        node: Some(self.key(node)),
                        text,
                        politeness,
                    });
                }
            }
        }
        text_base.clear();
        let now = Instant::now();
        for local in touched {
            if let Some(snap) =
                snapshot_for_local(self.app, &self.state, local, &self.app_name, now)
            {
                self.outbox.enqueue(local, snap, &self.counters);
            } else {
                self.outbox.remove(local);
            }
        }
        self.outbox.flush(&self.port, &self.counters);
    }

    fn key(&self, local: LocalId) -> NodeKey {
        NodeKey {
            app: self.app,
            local,
        }
    }

    fn push_event(&self, ev: NodeEvent) {
        self.port.push(ev);
    }

    fn handle_requests(
        &mut self,
        batch: Vec<BackendRequest>,
        frames_pending: bool,
        deadline: Instant,
    ) -> Vec<BackendRequest> {
        let mut fetch_cache: HashMap<NodeKey, Result<BackendReply, BackendError>> = HashMap::new();
        let mut iter = batch.into_iter();
        while let Some(req) = iter.next() {
            let now = Instant::now();
            if req.deadline.expired(now) {
                let _ = req.reply.send(Err(BackendError::Timeout));
                continue;
            }
            if now >= deadline {
                let mut left = vec![req];
                left.extend(iter);
                return left;
            }
            if self.apply_task.is_some() && !matches!(req.op, BackendOp::Probe) {
                let _ = req.reply.send(Err(BackendError::Busy));
                continue;
            }
            if self.actions_closed && matches!(req.op, BackendOp::Action(_)) {
                let _ = req.reply.send(Err(BackendError::Gone));
                continue;
            }
            if frames_pending && !matches!(req.op, BackendOp::Probe | BackendOp::Action(_)) {
                self.counters.bump_stale_read();
            }
            let op_deadline = deadline.min(req.deadline.0);
            let result = match &req.op {
                BackendOp::Fetch { node, .. } => {
                    if let Some(cached) = fetch_cache.get(node) {
                        cached.clone()
                    } else {
                        let res = self.run_op(&req.op, op_deadline);
                        fetch_cache.insert(*node, res.clone());
                        res
                    }
                }
                _ => self.run_op(&req.op, op_deadline),
            };
            if let Err(BackendError::Gone) = &result
                && matches!(req.op, BackendOp::Action(_))
            {
                self.actions_closed = true;
            }
            let _ = req.reply.send(result);
        }
        Vec::new()
    }

    fn run_op(&self, op: &BackendOp, deadline: Instant) -> Result<BackendReply, BackendError> {
        let env = QueryEnv {
            app: self.app,
            state: &self.state,
            app_name: &self.app_name,
            pid: self.pid,
            limits: &self.limits,
            actions: &self.io.actions,
            counters: &self.counters,
            deadline,
        };
        handle_op(&env, op)
    }

    /// Re-announce after preemption while preserving the tree state, then resync snapshots to
    /// the new `AppId`.
    async fn reattach(
        &mut self,
        ctx: &SessionCtx,
        scope: &ScopeKey,
        identity: AppIdentity,
    ) -> Result<(), CloseReason> {
        let old = self.app;
        let _ = self.registry.retire(old);
        let port = announce_with_retry(ctx, scope, &self.base_info, identity).await?;
        let new_app = port.app;
        let old_port = std::mem::replace(&mut self.port, port);
        drop(old_port);
        self.app = new_app;
        let requests = std::mem::replace(&mut self.port.requests, closed_receiver());
        self.requests = requests;
        self.actions_closed = false;
        let final_info = with_app_root(self.base_info.clone(), new_app);
        send_lifecycle(&self.port, AppLifecycle::Appeared(final_info)).await;
        send_lifecycle(&self.port, AppLifecycle::Ready).await;
        self.outbox = Outbox::new(self.limits.max_tree_nodes);
        let now = Instant::now();
        let locals: Vec<LocalId> = self.live_locals.iter().copied().collect();
        for local in locals {
            if let Some(snap) = snapshot_for_local(new_app, &self.state, local, &self.app_name, now)
            {
                self.outbox.enqueue(local, snap, &self.counters);
            }
        }
        self.outbox.flush(&self.port, &self.counters);
        if self.outbox.core_closed {
            return Err(CloseReason::CoreRetired);
        }
        Ok(())
    }

    async fn finish(mut self, reason: CloseReason) {
        if reason != CloseReason::CoreRetired {
            let mut trees: Vec<TreeId> = self.state.tree_ids().collect();
            trees.sort_unstable();
            for tree in trees {
                let removal = self.state.remove_tree(tree);
                for ev in removal.events {
                    match ev {
                        DerivedEvent::NodeRemoved { node } => {
                            self.push_event(NodeEvent::NodeRemoved {
                                node: self.key(node),
                            });
                        }
                        DerivedEvent::ChildrenChanged { node } => {
                            self.push_event(NodeEvent::ChildrenChanged {
                                node: self.key(node),
                            });
                        }
                        DerivedEvent::FocusChanged { .. }
                        | DerivedEvent::TreeRemoved { .. }
                        | DerivedEvent::TreeAdded { .. }
                        | DerivedEvent::PropertiesChanged { .. }
                        | DerivedEvent::TextChanged { .. }
                        | DerivedEvent::CaretMoved { .. }
                        | DerivedEvent::SelectionChanged { .. }
                        | DerivedEvent::Announcement { .. } => {}
                    }
                }
            }
            send_gone(&self.port).await;
        }
        self.counters.set_nodes_live(0);
        let _ = self.registry.retire(self.app);
        self.io.shutdown().await;
        // Drop the port after shutting down the transport so no task writes to it.
        drop(self.port);
    }
}
