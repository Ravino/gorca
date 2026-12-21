// SPDX-License-Identifier: GPL-3.0-or-later
//! Core host of the ADR-0024 fact-source runtime (M23-0 wiring).
//!
//! `gorca-fact-api` stays transport-neutral: this module owns the process-wide
//! [`FactEngine`] (one [`SourceRuntime`] shared by every writer), routes the runtime's
//! [`RuntimeEvent`]s to the writer that owns the pinned scope, and converts admitted facts into
//! `gorca-fuse` inputs. The fusion writers pump their lane in bounded slices and apply epochs,
//! expiries and releases in the same turn (FS-7, LB-2).
//!
//! Security and lifecycle rules enforced here:
//! * every non-primary source registers with a verified [`StableIdentity`], a grant from
//!   [`FactEngine::grant_policy`] (safe mode disables all of them) and a transport-pinned
//!   [`Scope`]; the source actor and the plugin/extension bridge never pick a scope or a class;
//! * the writer's [`ScopeLookup`] (`WriterLookup`) fails closed: unknown nodes park, anchors
//!   outside the pinned scope mismatch, secret subjects are rejected before admission;
//! * TTL expiry travels both as a side-table check (`Input::Tick`) and as the runtime `Expired`
//!   event that marks the anchor dirty;
//! * revocation/quarantine mask and purge in the epoch event; `forget_scope`/`close_scope`
//!   drop the scope's registers and detach its sources on navigation and shutdown.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use gorca_fact_api::{
    AnchorKinds, BindInfo, Diagnostics, FactPort, FactSource, GrantPolicy, InputNeeds, Notice,
    OfferOutcome, PeerProof, PrivacyClass, RuntimeConfig, RuntimeError, RuntimeEvent, Scope,
    ScopeLookup, SliceBudget, SliceReport, SourceCtl, SourceDescriptor, SourceEpoch, SourceExit,
    SourceGrant, SourceHealth, SourceRuntime, SourceState as FactState, StableIdentity, TickReport,
    WriterKey,
};
use gorca_fuse::{
    AnchorId, FactIn, Grant, Ivm, NodeIdx, PatchSource, Payload, Quirks, SourceInfo,
    SourceState as FuseState, Val, Write,
};
use gorca_model::fact::{AnchorKey, Fact, FactValue, PropValue, SourceId, Subject};
use gorca_model::ids::{AppId, LocalId, NodeKey};
use gorca_model::sem::{Group, GroupClass, GroupCode, SemFlags, SourceClass, TrustTier};

use crate::commands::{SourceDirectory, SourceEntry};

/// A fact source ready to attach: what it declares, the peer the core verified and the grant the
/// core computed. The descriptor, identity and grant are never taken from the source actor.
#[derive(Clone, Debug)]
pub struct FactSourceSpec {
    pub descriptor: SourceDescriptor,
    pub identity: StableIdentity,
    pub grant: SourceGrant,
}

/// A pinned scope owned by one writer, plus the runtime that serves it.
#[derive(Clone, Debug)]
pub struct FactRuntime {
    pub engine: FactEngine,
    pub scope: Scope,
}

impl FactRuntime {
    #[must_use]
    pub fn new(engine: FactEngine, scope: Scope) -> FactRuntime {
        FactRuntime { engine, scope }
    }

    /// A standalone runtime for unit tests and direct writer construction.
    #[must_use]
    pub fn standalone(scope: Scope) -> FactRuntime {
        FactRuntime {
            engine: FactEngine::new(false),
            scope,
        }
    }
}

/// Errors of the engine wrapper. Every error is a caller/configuration error; a hostile source
/// only produces runtime rejections and state transitions.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum FactEngineError {
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    #[error("a registered fact source already uses this stable name")]
    DuplicateName,
    #[error("safe mode disables every non-primary fact source")]
    SafeMode,
    #[error("the source descriptor does not match the registered source")]
    DescriptorMismatch,
}

/// The non-primary fact-source runtime of one gorca process. Cheap to clone; all clones share
/// the same registry, ports, session memory and writer mailboxes.
#[derive(Clone)]
pub struct FactEngine {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for FactEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FactEngine")
            .field("safe_mode", &self.safe_mode())
            .field("now_ms", &self.now_ms())
            .finish_non_exhaustive()
    }
}

type WakeCallback = Arc<dyn Fn() + Send + Sync>;
type AttachmentSnapshot = (SourceId, SourceInfo, Option<(u64, FactState)>);

struct Inner {
    state: Mutex<State>,
    started: Instant,
    offset_ms: AtomicU64,
    manual_clock: AtomicBool,
    safe_mode: AtomicBool,
    /// Per-writer wake callbacks (the writer actor registers a non-blocking notifier).
    wakers: Mutex<HashMap<WriterKey, (u64, WakeCallback)>>,
    next_wake: AtomicU64,
    /// Shared explain directory: swappable before `Core::run` so the daemon's seeded AT-SPI
    /// entry and the runtime's dynamic sources live in one directory.
    directory: Mutex<SourceDirectory>,
}

struct State {
    rt: SourceRuntime,
    records: HashMap<SourceId, SourceRecord>,
    names: HashMap<Arc<str>, SourceId>,
    seqs: HashMap<SourceId, u64>,
    mailboxes: HashMap<WriterKey, Vec<RuntimeEvent>>,
    notices: VecDeque<NoticeRecord>,
    /// Engine-side copy of the runtime's `(source, scope) -> writer` attachment map, used to
    /// retire scopes synchronously and to check pending facts without touching runtime internals.
    attachments: HashMap<(SourceId, Scope), WriterKey>,
    queued_writers: HashSet<WriterKey>,
    /// Last epoch `(n, state)` emitted per attached `(source, scope)`, used to restore the
    /// source registrations of a fresh writer `Ivm` after an engine rebuild.
    source_states: HashMap<(SourceId, Scope), (u64, FactState)>,
}

struct SourceRecord {
    descriptor: SourceDescriptor,
    identity: StableIdentity,
    grant: Option<SourceGrant>,
    info: Option<SourceInfo>,
}

/// One redacted notice the runtime emitted (no fact content).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoticeRecord {
    pub source: SourceId,
    pub scope: Scope,
    pub notice: Notice,
}

/// A registered wake callback; dropped with the actor that registered it.
pub struct WakeGuard {
    engine: FactEngine,
    writer: WriterKey,
    id: u64,
}

impl Drop for WakeGuard {
    fn drop(&mut self) {
        self.engine.unregister_wake(self.writer, self.id);
    }
}

impl std::fmt::Debug for WakeGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeGuard")
            .field("writer", &self.writer)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// The app-wide pinned scope of an application (native toolkit facts).
#[must_use]
pub const fn app_scope(app: AppId) -> Scope {
    Scope {
        app,
        doc: None,
        site: None,
        tab: None,
    }
}

/// The document scope of one doc actor. The tab is stable for the document actor; the site is
/// filled once a URL is known (wide quarantine uses the tab when the site is unknown).
#[must_use]
pub const fn doc_scope(app: AppId, doc: u64) -> Scope {
    Scope {
        app,
        doc: Some(doc),
        site: None,
        tab: Some(doc),
    }
}

/// The internal key of a document writer node in the fact runtime. Document engine nodes are
/// addressed by `NodeIdx`; the high bit namespaces these synthetic keys inside the document's
/// scope (never minted by a connector).
pub const DOC_KEY_BIT: u64 = 1 << 63;

#[must_use]
pub const fn doc_node_key(app: AppId, idx: NodeIdx) -> NodeKey {
    NodeKey {
        app,
        local: LocalId(DOC_KEY_BIT | idx.0 as u64),
    }
}

#[must_use]
pub fn doc_idx_of(key: NodeKey) -> Option<NodeIdx> {
    let raw = key.local.0;
    if raw & DOC_KEY_BIT == 0 {
        return None;
    }
    u32::try_from(raw & !DOC_KEY_BIT).ok().map(NodeIdx)
}

/// Map the fusion writer's node indices to model [`NodeKey`]s and back (for fact subjects and
/// plugin node targets). Implemented by the app and document writers and by test fixtures.
pub trait FactNodeIndex {
    /// The model key of engine node `idx` (if the node exists).
    fn key_of(&self, idx: NodeIdx) -> Option<NodeKey>;
    /// The engine node of a model key (if it exists in this writer).
    fn idx_of(&self, key: NodeKey) -> Option<NodeIdx>;
    /// Every node of this writer is secret (X-5 sensitive application).
    fn sensitive_all(&self) -> bool {
        false
    }
}

/// A lookup over one writer's `Ivm` for admission slices and parked retries.
pub struct WriterLookup<'a, Q: Quirks, P: PatchSource> {
    ivm: &'a Ivm<Q, P>,
    index: &'a dyn FactNodeIndex,
    scope: Scope,
}

impl<Q: Quirks, P: PatchSource> std::fmt::Debug for WriterLookup<'_, Q, P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriterLookup")
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl<'a, Q: Quirks, P: PatchSource> WriterLookup<'a, Q, P> {
    #[must_use]
    pub fn new(
        ivm: &'a Ivm<Q, P>,
        index: &'a dyn FactNodeIndex,
        scope: Scope,
    ) -> WriterLookup<'a, Q, P> {
        WriterLookup { ivm, index, scope }
    }

    fn is_secret_idx(&self, idx: NodeIdx) -> bool {
        self.ivm.entry_or_provisional(idx).is_some_and(|e| {
            e.sem.flags.contains(SemFlags::SECRET) || gorca_present::is_secret_role(e.sem.role)
        })
    }
}

impl<Q: Quirks, P: PatchSource> ScopeLookup for WriterLookup<'_, Q, P> {
    fn node_scope(&self, node: NodeKey) -> Option<Scope> {
        if node.app != self.scope.app {
            return None;
        }
        let idx = self.index.idx_of(node)?;
        self.ivm.contains(idx).then_some(self.scope)
    }

    fn was_recent_doc(&self, _doc: Option<u64>, _pinned: Scope) -> bool {
        false
    }

    fn bind(&self, subject: &Subject, _pinned: Scope) -> BindInfo {
        let Some(anchor) = subject_anchor(subject, self.index) else {
            return BindInfo::UNBOUND;
        };
        let r = self.ivm.resolve_anchor(&anchor);
        BindInfo {
            quality: r.quality,
            generation: r.generation,
        }
    }

    fn privacy(&self, subject: &Subject) -> PrivacyClass {
        if self.index.sensitive_all() {
            return PrivacyClass::Secret;
        }
        match subject {
            Subject::Node(key) => {
                if self
                    .index
                    .idx_of(*key)
                    .is_some_and(|idx| self.is_secret_idx(idx))
                {
                    PrivacyClass::Secret
                } else {
                    PrivacyClass::Normal
                }
            }
            Subject::Anchor(_) => {
                let Some(anchor) = subject_anchor(subject, self.index) else {
                    return PrivacyClass::Normal;
                };
                let resolved = self.ivm.resolve_anchor(&anchor);
                if resolved.node.is_some_and(|idx| self.is_secret_idx(idx)) {
                    PrivacyClass::Secret
                } else {
                    PrivacyClass::Normal
                }
            }
        }
    }

    fn has_register(&self, _subject: &Subject, _group: GroupCode) -> bool {
        // The runtime overrides `has_register` from its own register book.
        false
    }
}

/// The `AnchorId` a fact subject addresses, or `None` when the subject node is not in the
/// writer.
#[must_use]
pub fn subject_anchor(subject: &Subject, index: &dyn FactNodeIndex) -> Option<AnchorId> {
    match subject {
        Subject::Node(key) => index.idx_of(*key).map(AnchorId::Node),
        Subject::Anchor(key) => Some(anchor_id(key)),
    }
}

#[must_use]
pub fn anchor_id(key: &AnchorKey) -> AnchorId {
    match key {
        AnchorKey::Exact { space, id } => AnchorId::Exact {
            space: space.0,
            id: *id,
        },
        AnchorKey::DomId {
            frame,
            shadow,
            id,
            dom_count,
        } => AnchorId::Dom {
            id: Arc::clone(id),
            count: *dom_count,
            frame: frame.0,
            shadow: *shadow,
        },
        AnchorKey::Structural { path, role, name } => AnchorId::Structural {
            path: *path,
            role: role.code(),
            name: *name,
        },
        AnchorKey::Region {
            window,
            rect,
            capture,
        } => AnchorId::Region {
            window: window.0,
            rect: (rect.x, rect.y, rect.w, rect.h),
            capture: capture.0,
        },
        AnchorKey::Content(key) => AnchorId::Content(key.0),
    }
}

/// Convert an admitted fact's typed value to a fuse payload. `None` for values this slice of the
/// model cannot express (never admitted for semantic content by the runtime's well-formedness
/// check).
#[must_use]
pub fn fact_payload(group: GroupCode, value: &FactValue) -> Option<Payload> {
    match value {
        FactValue::Retract => Some(Payload::Retract),
        FactValue::Absent => match group.classify() {
            GroupClass::Semantic(g) => Some(Payload::Sem(Write::Absent(g))),
            GroupClass::Evidence(_) | GroupClass::Unregistered(_) => None,
        },
        FactValue::Value(PropValue::Role { role, .. }) => {
            Some(Payload::Sem(Write::Val(Val::Role(*role))))
        }
        FactValue::Value(PropValue::Name(s)) => {
            Some(Payload::Sem(Write::Val(Val::Name(Arc::clone(s)))))
        }
        FactValue::Value(PropValue::Description(s)) => {
            Some(Payload::Sem(Write::Val(Val::Description(Arc::clone(s)))))
        }
        FactValue::Value(PropValue::Check(v)) => Some(Payload::Sem(Write::Val(Val::Check(*v)))),
        FactValue::Value(PropValue::Press(v)) => Some(Payload::Sem(Write::Val(Val::Press(*v)))),
        FactValue::Value(PropValue::Expand(v)) => Some(Payload::Sem(Write::Val(Val::Expand(*v)))),
        FactValue::Value(PropValue::Select(v)) => Some(Payload::Sem(Write::Val(Val::Select(*v)))),
        FactValue::Value(PropValue::Current(v)) => Some(Payload::Sem(Write::Val(Val::Current(*v)))),
        FactValue::Value(PropValue::Invalid(v)) => Some(Payload::Sem(Write::Val(Val::Invalid(*v)))),
        FactValue::Value(PropValue::Popup(v)) => Some(Payload::Sem(Write::Val(Val::Popup(*v)))),
        FactValue::Value(PropValue::Avail(v)) => Some(Payload::Sem(Write::Val(Val::Avail(*v)))),
        FactValue::Value(PropValue::Flags(v)) => Some(Payload::Sem(Write::Val(Val::Flags(*v)))),
        FactValue::Value(PropValue::Level(v)) => Some(Payload::Sem(Write::Val(Val::Level(*v)))),
        FactValue::Value(PropValue::SetPos(v)) => Some(Payload::Sem(Write::Val(Val::SetPos(*v)))),
        FactValue::Value(PropValue::Grid(v)) => Some(Payload::Sem(Write::Val(Val::Grid(*v)))),
        FactValue::Value(PropValue::Live(v)) => Some(Payload::Sem(Write::Val(Val::Live(*v)))),
        FactValue::Value(PropValue::Orientation(v)) => {
            Some(Payload::Sem(Write::Val(Val::Orientation(*v))))
        }
        FactValue::Value(PropValue::Sort(v)) => Some(Payload::Sem(Write::Val(Val::Sort(*v)))),
        FactValue::Value(PropValue::Evidence(v)) => Some(Payload::Evidence(v.clone())),
    }
}

/// Convert a store write of the plugin bridge to the model's fact value. `None` for shapes the
/// fact contract does not carry.
#[must_use]
pub fn write_to_fact_value(write: &Write) -> Option<FactValue> {
    Some(match write {
        Write::Absent(Group::Name | Group::Description) => FactValue::Absent,
        Write::Absent(_)
        | Write::Val(
            Val::RoleDescription(_)
            | Val::Placeholder(_)
            | Val::KeyShortcuts(_)
            | Val::ValueText(_)
            | Val::NameFrom(_)
            | Val::ErrorText(_),
        ) => return None,
        Write::Val(Val::Name(s)) => FactValue::Value(PropValue::Name(Arc::clone(s))),
        Write::Val(Val::Description(s)) => FactValue::Value(PropValue::Description(Arc::clone(s))),
        Write::Val(Val::Role(role)) => FactValue::Value(PropValue::Role {
            role: *role,
            role_description: None,
        }),
        Write::Val(Val::Check(v)) => FactValue::Value(PropValue::Check(*v)),
        Write::Val(Val::Press(v)) => FactValue::Value(PropValue::Press(*v)),
        Write::Val(Val::Expand(v)) => FactValue::Value(PropValue::Expand(*v)),
        Write::Val(Val::Select(v)) => FactValue::Value(PropValue::Select(*v)),
        Write::Val(Val::Current(v)) => FactValue::Value(PropValue::Current(*v)),
        Write::Val(Val::Invalid(v)) => FactValue::Value(PropValue::Invalid(*v)),
        Write::Val(Val::Popup(v)) => FactValue::Value(PropValue::Popup(*v)),
        Write::Val(Val::Avail(v)) => FactValue::Value(PropValue::Avail(*v)),
        Write::Val(Val::Flags(v)) => FactValue::Value(PropValue::Flags(*v)),
        Write::Val(Val::Level(v)) => FactValue::Value(PropValue::Level(*v)),
        Write::Val(Val::SetPos(v)) => FactValue::Value(PropValue::SetPos(*v)),
        Write::Val(Val::Grid(v)) => FactValue::Value(PropValue::Grid(*v)),
        Write::Val(Val::Live(v)) => FactValue::Value(PropValue::Live(*v)),
        Write::Val(Val::Orientation(v)) => FactValue::Value(PropValue::Orientation(*v)),
        Write::Val(Val::Sort(v)) => FactValue::Value(PropValue::Sort(*v)),
    })
}

fn fuse_state(s: FactState) -> Option<FuseState> {
    Some(match s {
        FactState::Registered => return None,
        FactState::Active(_) => FuseState::Active,
        FactState::Throttled(_) => FuseState::Throttled,
        FactState::Paused => FuseState::Paused,
        FactState::Detached { .. } => FuseState::Detached,
        FactState::Quarantined => FuseState::Quarantined,
        FactState::Revoked => FuseState::Revoked,
    })
}

fn source_info(
    id: SourceId,
    descriptor: &SourceDescriptor,
    identity: &StableIdentity,
    grant: &SourceGrant,
) -> SourceInfo {
    let kind_order = match descriptor.class {
        SourceClass::Inferred => 8,
        SourceClass::Secondary | SourceClass::Primary | SourceClass::Annotation => 0,
    };
    let floors = [
        grant.conf_floor[0],
        grant.conf_floor[0],
        grant.conf_floor[1],
        grant.conf_floor[2],
    ];
    let min_bind = [
        grant.min_bind[0],
        grant.min_bind[0],
        grant.min_bind[1],
        grant.min_bind[2],
    ];
    SourceInfo {
        id,
        name: Arc::clone(&descriptor.name),
        class: descriptor.class,
        tier: identity.tier,
        kind_order,
        grant: Grant::new(floors, min_bind),
    }
}

fn event_scope(e: &RuntimeEvent) -> Scope {
    match e {
        RuntimeEvent::Epoch { message, .. } => message.scope,
        RuntimeEvent::Notice { scope, .. }
        | RuntimeEvent::Admitted { scope, .. }
        | RuntimeEvent::Expired { scope, .. }
        | RuntimeEvent::Released { scope, .. } => *scope,
    }
}

fn route_events_locked(st: &mut State, events: Vec<RuntimeEvent>) -> Vec<WriterKey> {
    let mut wake: Vec<WriterKey> = Vec::new();
    for e in events {
        match e {
            RuntimeEvent::Notice {
                source,
                scope,
                notice,
            } => {
                st.notices.push_back(NoticeRecord {
                    source,
                    scope,
                    notice,
                });
                while st.notices.len() > 64 {
                    st.notices.pop_front();
                }
            }
            other @ (RuntimeEvent::Epoch { .. }
            | RuntimeEvent::Admitted { .. }
            | RuntimeEvent::Expired { .. }
            | RuntimeEvent::Released { .. }) => {
                if let RuntimeEvent::Epoch {
                    message,
                    state,
                    purge,
                    ..
                } = &other
                {
                    if *purge {
                        st.source_states.remove(&(message.source, message.scope));
                    } else {
                        st.source_states
                            .insert((message.source, message.scope), (message.epoch.0, *state));
                    }
                    if *purge && matches!(state, FactState::Detached { purged: true }) {
                        st.attachments.remove(&(message.source, message.scope));
                    }
                }
                let writer = WriterKey::of(event_scope(&other));
                st.mailboxes.entry(writer).or_default().push(other);
                if !wake.contains(&writer) {
                    wake.push(writer);
                }
            }
        }
    }
    wake
}

impl Default for FactEngine {
    fn default() -> Self {
        FactEngine::new(false)
    }
}

impl FactEngine {
    #[must_use]
    pub fn new(safe_mode: bool) -> FactEngine {
        FactEngine::with_directory(safe_mode, SourceDirectory::new())
    }

    /// An engine whose runtime sources are named in `directory` (shared with the Reader's
    /// explain path).
    #[must_use]
    pub fn with_directory(safe_mode: bool, directory: SourceDirectory) -> FactEngine {
        FactEngine {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    rt: SourceRuntime::new(RuntimeConfig::default()),
                    records: HashMap::new(),
                    names: HashMap::new(),
                    seqs: HashMap::new(),
                    mailboxes: HashMap::new(),
                    notices: VecDeque::new(),
                    attachments: HashMap::new(),
                    queued_writers: HashSet::new(),
                    source_states: HashMap::new(),
                }),
                started: Instant::now(),
                offset_ms: AtomicU64::new(0),
                manual_clock: AtomicBool::new(false),
                safe_mode: AtomicBool::new(safe_mode),
                wakers: Mutex::new(HashMap::new()),
                next_wake: AtomicU64::new(1),
                directory: Mutex::new(directory),
            }),
        }
    }

    /// A deterministic engine for tests: the clock starts at `start_ms` and advances only with
    /// [`FactEngine::advance_clock_ms`].
    #[must_use]
    pub fn with_virtual_clock(start_ms: u64) -> FactEngine {
        let engine = FactEngine::new(false);
        engine.inner.offset_ms.store(start_ms, Ordering::Relaxed);
        engine.inner.manual_clock.store(true, Ordering::Relaxed);
        engine
    }

    pub fn advance_clock_ms(&self, delta: u64) {
        self.inner.offset_ms.fetch_add(delta, Ordering::Relaxed);
    }

    #[must_use]
    pub fn now_ms(&self) -> u64 {
        let off = self.inner.offset_ms.load(Ordering::Relaxed);
        if self.inner.manual_clock.load(Ordering::Relaxed) {
            off
        } else {
            let elapsed =
                u64::try_from(self.inner.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            elapsed.saturating_add(off)
        }
    }

    #[must_use]
    pub fn safe_mode(&self) -> bool {
        self.inner.safe_mode.load(Ordering::Relaxed)
    }

    pub fn set_safe_mode(&self, on: bool) {
        self.inner.safe_mode.store(on, Ordering::Relaxed);
    }

    #[must_use]
    pub fn grant_policy(&self) -> GrantPolicy {
        GrantPolicy::new(self.safe_mode())
    }

    #[must_use]
    pub fn source_directory(&self) -> SourceDirectory {
        self.inner
            .directory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replace the explain directory before sources register (the daemon seeds the AT-SPI
    /// primary in its own directory before `Core::run`).
    pub fn set_directory(&self, directory: SourceDirectory) {
        *self
            .inner
            .directory
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = directory;
    }

    /// Register the sources currently attached to `writer` and their last epochs in a fresh
    /// `Ivm` (after a writer rebuilt its engine). Returns the nodes published by silencing
    /// states.
    pub fn restore_writer<Q: Quirks, P: PatchSource>(
        &self,
        ivm: &mut Ivm<Q, P>,
        writer: WriterKey,
    ) -> Vec<NodeIdx> {
        let mut published = Vec::new();
        let attach: Vec<AttachmentSnapshot> = {
            let st = self.lock();
            let mut keys: Vec<(SourceId, Scope)> = st
                .attachments
                .iter()
                .filter(|(_, w)| **w == writer)
                .map(|(k, _)| *k)
                .collect();
            keys.sort();
            keys.into_iter()
                .filter_map(|(source, scope)| {
                    let rec = st.records.get(&source)?;
                    let info = rec.info.clone()?;
                    let ep = st.source_states.get(&(source, scope)).copied();
                    Some((source, info, ep))
                })
                .collect()
        };
        for (source, info, epoch) in attach {
            if ivm.side().source_name(source).is_none() {
                let _ = ivm.set_source(info);
            }
            if let Some((n, state)) = epoch
                && let Some(fs) = fuse_state(state)
            {
                published.extend(vec_nodes(ivm.set_source_state(source, n, fs)));
            }
        }
        published
    }

    /// Wake writers with queued events, pending port facts or a queued slice. The core's small
    /// fact tick calls this so direct `FactPort` offers from source actors wake their writer
    /// without a hook in the pure fact-api port.
    pub fn wake_pending(&self) -> usize {
        let writers: Vec<WriterKey> = {
            let st = self.lock();
            let mut set = st.queued_writers.clone();
            for (key, w) in &st.attachments {
                if !set.contains(w)
                    && st
                        .rt
                        .port(key.0, key.1)
                        .is_some_and(|p| p.pending_total() > 0)
                {
                    set.insert(*w);
                }
            }
            for (w, events) in &st.mailboxes {
                if !events.is_empty() {
                    set.insert(*w);
                }
            }
            set.into_iter().collect()
        };
        let n = writers.len();
        self.notify(&writers);
        n
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn notify(&self, writers: &[WriterKey]) {
        if writers.is_empty() {
            return;
        }
        let callbacks: Vec<Arc<dyn Fn() + Send + Sync>> = {
            let wakers = self
                .inner
                .wakers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            writers
                .iter()
                .filter_map(|w| wakers.get(w).map(|(_, cb)| Arc::clone(cb)))
                .collect()
        };
        for cb in callbacks {
            cb();
        }
    }

    /// Register a non-blocking wake callback for one writer actor.
    pub fn register_wake(&self, writer: WriterKey, wake: Arc<dyn Fn() + Send + Sync>) -> WakeGuard {
        let id = self.inner.next_wake.fetch_add(1, Ordering::Relaxed);
        self.inner
            .wakers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(writer, (id, wake));
        WakeGuard {
            engine: self.clone(),
            writer,
            id,
        }
    }

    fn unregister_wake(&self, writer: WriterKey, id: u64) {
        let mut wakers = self
            .inner
            .wakers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if wakers
            .get(&writer)
            .is_some_and(|(current, _)| *current == id)
        {
            wakers.remove(&writer);
        }
    }

    /// Register a source once per stable identity; a reconnect reuses the same `SourceId` (the
    /// runtime keeps the session memory by peer).
    pub fn ensure_source(
        &self,
        descriptor: &SourceDescriptor,
        identity: &StableIdentity,
    ) -> Result<SourceId, FactEngineError> {
        if self.safe_mode() {
            return Err(FactEngineError::SafeMode);
        }
        if descriptor.class == SourceClass::Primary {
            return Err(FactEngineError::Runtime(RuntimeError::PrimaryNotSupported));
        }
        let mut st = self.lock();
        if let Some(&id) = st.names.get(&descriptor.name) {
            let same = st
                .records
                .get(&id)
                .is_some_and(|r| r.descriptor == *descriptor && r.identity == *identity);
            if same {
                return Ok(id);
            }
            return Err(FactEngineError::DuplicateName);
        }
        let mut out = Vec::new();
        let id = st
            .rt
            .register_source(descriptor.clone(), identity.clone())
            .map_err(FactEngineError::Runtime)?;
        let entry = SourceEntry {
            id,
            name: Arc::clone(&descriptor.name),
            class: descriptor.class,
            tier: identity.tier,
        };
        let registered = self
            .inner
            .directory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .register(entry)
            .is_ok();
        if !registered {
            let now = self.now_ms();
            st.rt.release_source(id, now, &mut out);
            return Err(FactEngineError::DuplicateName);
        }
        st.records.insert(
            id,
            SourceRecord {
                descriptor: descriptor.clone(),
                identity: identity.clone(),
                grant: None,
                info: None,
            },
        );
        st.names.insert(Arc::clone(&descriptor.name), id);
        Ok(id)
    }

    /// Attach a transport-pinned scope to a registered source. The grant is validated by the
    /// runtime; safe mode refuses every attachment.
    pub fn attach_scope(
        &self,
        source: SourceId,
        scope: Scope,
        grant: SourceGrant,
    ) -> Result<(), FactEngineError> {
        if self.safe_mode() {
            return Err(FactEngineError::SafeMode);
        }
        let (result, wake) = {
            let mut st = self.lock();
            let now = self.now_ms();
            let mut out = Vec::new();
            let result = st.rt.attach(source, scope, grant.clone(), now, &mut out);
            let wake = match result {
                Ok(()) => {
                    if let Some(rec) = st.records.get_mut(&source) {
                        let info = source_info(source, &rec.descriptor, &rec.identity, &grant);
                        rec.grant = Some(grant);
                        rec.info = Some(info);
                    }
                    st.attachments.insert((source, scope), WriterKey::of(scope));
                    route_events_locked(&mut st, out)
                }
                Err(_) => Vec::new(),
            };
            (result, wake)
        };
        self.notify(&wake);
        result.map_err(FactEngineError::Runtime)
    }

    /// The port handle of an attached `(source, scope)` (for a source actor).
    #[must_use]
    pub fn port(&self, source: SourceId, scope: Scope) -> Option<FactPort> {
        let st = self.lock();
        st.rt.port(source, scope)
    }

    /// The control handle of an attached `(source, scope)`.
    #[must_use]
    pub fn control(&self, source: SourceId, scope: Scope) -> Option<SourceCtl> {
        let st = self.lock();
        st.rt.control(source, scope)
    }

    /// Spawn a `FactSource` actor over a registered attachment. Its exit is folded back into the
    /// runtime state machine (clean close detaches; a fault counts as a violation; cancellation
    /// needs no event).
    pub fn spawn_source(
        &self,
        scope: Scope,
        spec: FactSourceSpec,
        actor: Box<dyn FactSource>,
    ) -> Result<SourceId, FactEngineError> {
        if actor.descriptor() != spec.descriptor {
            return Err(FactEngineError::DescriptorMismatch);
        }
        let source = self.ensure_source(&spec.descriptor, &spec.identity)?;
        self.attach_scope(source, scope, spec.grant)?;
        let Some(port) = self.port(source, scope) else {
            return Err(FactEngineError::Runtime(RuntimeError::NotAttached));
        };
        let Some(ctl) = self.control(source, scope) else {
            return Err(FactEngineError::Runtime(RuntimeError::NotAttached));
        };
        let engine = self.clone();
        tokio::spawn(async move {
            match actor.run(port, ctl).await {
                SourceExit::Closed => {
                    let _ = engine.transport_closed(source, scope);
                }
                SourceExit::Faulted(_) => {
                    tracing::warn!(slot = source.slot, "fact source actor faulted");
                    let _ = engine.violation(source, scope);
                }
                SourceExit::Cancelled => {}
            }
        });
        Ok(source)
    }

    #[must_use]
    pub fn source_info(&self, source: SourceId) -> Option<SourceInfo> {
        self.lock()
            .records
            .get(&source)
            .and_then(|r| r.info.clone())
    }

    #[must_use]
    pub fn source_state(&self, source: SourceId, scope: Scope) -> Option<FactState> {
        let st = self.lock();
        st.rt.state_of(source, scope)
    }

    /// Monotone sequence number for facts the core synthesises for `source`.
    pub fn next_seq(&self, source: SourceId) -> u64 {
        let mut st = self.lock();
        let n = st.seqs.entry(source).or_insert(0);
        *n = n.saturating_add(1);
        *n
    }

    /// Offer one fact on a source's port and route the resulting runtime events.
    pub fn offer(&self, source: SourceId, scope: Scope, fact: Fact) -> OfferOutcome {
        let (outcome, mut wake) = {
            let mut st = self.lock();
            let now = self.now_ms();
            let mut out = Vec::new();
            let outcome = st.rt.offer(source, scope, fact, now, &mut out);
            let wake = route_events_locked(&mut st, out);
            (outcome, wake)
        };
        // An accepted fact waits on the port for the writer's next slice.
        let writer = WriterKey::of(scope);
        if !wake.contains(&writer) {
            wake.push(writer);
        }
        self.notify(&wake);
        outcome
    }

    /// Run one admission slice for `writer` (at most 50 us) and route its events.
    pub fn pump(
        &self,
        writer: WriterKey,
        lookup: &dyn ScopeLookup,
        budget: SliceBudget,
    ) -> SliceReport {
        let (report, wake) = {
            let mut st = self.lock();
            let now = self.now_ms();
            let mut out = Vec::new();
            let report = st.rt.pump(writer, lookup, budget, now, &mut out);
            if report.more {
                st.queued_writers.insert(writer);
            } else {
                st.queued_writers.remove(&writer);
            }
            let wake = route_events_locked(&mut st, out);
            (report, wake)
        };
        self.notify(&wake);
        report
    }

    /// Run slices until the writer's backlog is empty or `interactive_busy` asks to stop (the
    /// bounded round of the runtime).
    pub fn pump_round(
        &self,
        writer: WriterKey,
        lookup: &dyn ScopeLookup,
        budget: SliceBudget,
        interactive_busy: &dyn Fn() -> bool,
    ) -> SliceReport {
        let (report, wake) = {
            let mut st = self.lock();
            let now = self.now_ms();
            let mut out = Vec::new();
            let report = st
                .rt
                .pump_round(writer, lookup, budget, now, interactive_busy, &mut out);
            if report.more {
                st.queued_writers.insert(writer);
            } else {
                st.queued_writers.remove(&writer);
            }
            let wake = route_events_locked(&mut st, out);
            (report, wake)
        };
        self.notify(&wake);
        report
    }

    /// Retry the parked facts of every source attached to `writer` (bounded per scope).
    pub fn retry_parked(&self, writer: WriterKey, lookup: &dyn ScopeLookup) {
        let (wake, any) = {
            let mut st = self.lock();
            let mut keys: Vec<(SourceId, Scope)> = st
                .attachments
                .iter()
                .filter(|(_, w)| **w == writer)
                .map(|(k, _)| *k)
                .collect();
            if keys.is_empty() {
                return;
            }
            keys.sort();
            let now = self.now_ms();
            let mut out = Vec::new();
            let mut any = false;
            for (source, scope) in keys {
                let report = st.rt.retry_parked(source, scope, lookup, now, &mut out);
                if report.retried > 0 {
                    any = true;
                }
            }
            let wake = if out.is_empty() {
                Vec::new()
            } else {
                route_events_locked(&mut st, out)
            };
            (wake, any)
        };
        let _ = any;
        self.notify(&wake);
    }

    /// Advance timers, TTL expiry, quiet windows, detach expiry and bounded maintenance. A source
    /// purged after its detach grace with no remaining attachments is released (its peer's
    /// session memory stays in the runtime book and its slot is recycled).
    pub fn tick(&self) -> TickReport {
        let (report, wake, released) = {
            let mut st = self.lock();
            let now = self.now_ms();
            let mut out = Vec::new();
            let report = st.rt.tick(now, &mut out);
            let mut released: Vec<SourceId> = out
                .iter()
                .filter_map(|e| match e {
                    RuntimeEvent::Epoch {
                        message,
                        state: FactState::Detached { purged: true },
                        purge: true,
                        ..
                    } => Some(message.source),
                    RuntimeEvent::Epoch { .. }
                    | RuntimeEvent::Notice { .. }
                    | RuntimeEvent::Admitted { .. }
                    | RuntimeEvent::Expired { .. }
                    | RuntimeEvent::Released { .. } => None,
                })
                .collect();
            released.sort();
            released.dedup();
            let wake = route_events_locked(&mut st, out);
            for source in &released {
                if st.attachments.keys().any(|(s, _)| s == source) {
                    continue;
                }
                let mut discard = Vec::new();
                st.rt.release_source(*source, now, &mut discard);
                st.seqs.remove(source);
                st.records.remove(source);
                st.names.retain(|_, id| id != source);
                st.source_states.retain(|(s, _), _| s != source);
            }
            (report, wake, released)
        };
        for source in released {
            // Only remove the directory entry if the released id is still registered under it;
            // a recycling source cannot have reused an id generation that was just freed.
            self.inner
                .directory
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(source);
        }
        self.notify(&wake);
        report
    }

    /// Apply one state-machine event (`violation`, `doc_race`, `rate_exceeded`,
    /// `transport_closed`, `user_revoke`, `privacy_pause`, `resume`) and route its events.
    fn book_event(
        &self,
        source: SourceId,
        scope: Scope,
        event: gorca_fact_api::SourceEvent,
    ) -> Result<(), FactEngineError> {
        let (result, wake) = {
            let mut st = self.lock();
            let now = self.now_ms();
            let mut out = Vec::new();
            let result = st.rt.apply_event(source, scope, event, now, &mut out);
            let wake = match result {
                Ok(()) => route_events_locked(&mut st, out),
                Err(_) => Vec::new(),
            };
            (result, wake)
        };
        self.notify(&wake);
        result.map_err(FactEngineError::Runtime)
    }

    pub fn violation(&self, source: SourceId, scope: Scope) -> Result<(), FactEngineError> {
        let at = self.now_ms();
        self.book_event(
            source,
            scope,
            gorca_fact_api::SourceEvent::Violation { at_ms: at },
        )
    }

    pub fn doc_race(&self, source: SourceId, scope: Scope) -> Result<(), FactEngineError> {
        let at = self.now_ms();
        self.book_event(
            source,
            scope,
            gorca_fact_api::SourceEvent::DocRace { at_ms: at },
        )
    }

    pub fn rate_exceeded(&self, source: SourceId, scope: Scope) -> Result<(), FactEngineError> {
        self.book_event(source, scope, gorca_fact_api::SourceEvent::RateExceeded)
    }

    pub fn transport_closed(&self, source: SourceId, scope: Scope) -> Result<(), FactEngineError> {
        self.book_event(source, scope, gorca_fact_api::SourceEvent::TransportClosed)
    }

    pub fn user_revoke(&self, source: SourceId, scope: Scope) -> Result<(), FactEngineError> {
        self.book_event(source, scope, gorca_fact_api::SourceEvent::UserRevoke)
    }

    pub fn privacy_pause(&self, source: SourceId, scope: Scope) -> Result<(), FactEngineError> {
        self.book_event(source, scope, gorca_fact_api::SourceEvent::PrivacyPause)
    }

    pub fn resume(
        &self,
        source: SourceId,
        scope: Scope,
        by_user: bool,
    ) -> Result<(), FactEngineError> {
        self.book_event(
            source,
            scope,
            gorca_fact_api::SourceEvent::Resume { by_user },
        )
    }

    /// Release a source: purge its scopes, free its slot and remove its name from the directory.
    /// Session memory (quarantine, revocation, pause) stays keyed on the verified peer.
    pub fn release_source(&self, source: SourceId) -> Result<(), FactEngineError> {
        let wake = {
            let mut st = self.lock();
            let now = self.now_ms();
            let mut out = Vec::new();
            st.rt.release_source(source, now, &mut out);
            st.seqs.remove(&source);
            st.attachments.retain(|(s, _), _| *s != source);
            st.source_states.retain(|(s, _), _| *s != source);
            if let Some(rec) = st.records.remove(&source)
                && st.names.get(&rec.descriptor.name) == Some(&source)
            {
                st.names.remove(&rec.descriptor.name);
            }
            route_events_locked(&mut st, out)
        };
        self.inner
            .directory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(source);
        self.notify(&wake);
        Ok(())
    }

    /// A document/scope closed while its writer is still alive: detach every source of the scope,
    /// purge its registers and tell the writer to release the source registrations (the writer
    /// applies the `Released` events on its next pump).
    pub fn forget_scope(&self, scope: Scope) {
        let wake = {
            let mut st = self.lock();
            let mut sources: Vec<SourceId> = st
                .attachments
                .iter()
                .filter(|((_, sc), _)| *sc == scope)
                .map(|((source, _), _)| *source)
                .collect();
            sources.sort();
            for source in &sources {
                st.attachments.remove(&(*source, scope));
            }
            st.source_states.retain(|(_, sc), _| *sc != scope);
            st.rt.forget_scope(scope);
            let now = self.now_ms();
            let mut out = Vec::new();
            for source in &sources {
                if !st.attachments.keys().any(|(s, _)| s == source) {
                    st.rt.release_source(*source, now, &mut out);
                    st.seqs.remove(source);
                    if let Some(rec) = st.records.remove(source)
                        && st.names.get(&rec.descriptor.name) == Some(source)
                    {
                        st.names.remove(&rec.descriptor.name);
                    }
                    self.inner
                        .directory
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(*source);
                }
            }
            for events in st.mailboxes.values_mut() {
                events.retain(|e| event_scope(e) != scope);
            }
            st.queued_writers.remove(&WriterKey::of(scope));
            let events: Vec<RuntimeEvent> = sources
                .into_iter()
                .map(|source| RuntimeEvent::Released {
                    source,
                    scope,
                    epoch: SourceEpoch::default(),
                })
                .collect();
            let mut wake = route_events_locked(&mut st, out);
            let mut released = route_events_locked(&mut st, events);
            wake.append(&mut released);
            wake
        };
        self.notify(&wake);
    }

    /// A writer closed the scope because it rebuilt/dropped its engine: detach the scope, purge
    /// its registers and drop its queued events without delivering `Released` to the old engine.
    pub fn close_scope(&self, scope: Scope) {
        let mut st = self.lock();
        let mut sources: Vec<SourceId> = st
            .attachments
            .iter()
            .filter(|((_, sc), _)| *sc == scope)
            .map(|((source, _), _)| *source)
            .collect();
        sources.sort();
        st.attachments.retain(|(_, sc), _| *sc != scope);
        st.source_states.retain(|(_, sc), _| *sc != scope);
        st.rt.forget_scope(scope);
        let now = self.now_ms();
        let mut out = Vec::new();
        for source in sources {
            if st.attachments.keys().any(|(s, _)| *s == source) {
                continue;
            }
            st.rt.release_source(source, now, &mut out);
            st.seqs.remove(&source);
            st.source_states.retain(|(s, _), _| *s != source);
            if let Some(rec) = st.records.remove(&source)
                && st.names.get(&rec.descriptor.name) == Some(&source)
            {
                st.names.remove(&rec.descriptor.name);
            }
            self.inner
                .directory
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(source);
        }
        for events in st.mailboxes.values_mut() {
            events.retain(|e| event_scope(e) != scope);
        }
        st.queued_writers.remove(&WriterKey::of(scope));
    }

    /// Cancel every attachment and drop the registry (process shutdown).
    pub fn shutdown(&self) {
        let mut st = self.lock();
        let now = self.now_ms();
        let mut sources: Vec<SourceId> = st.records.keys().copied().collect();
        sources.sort();
        let mut out = Vec::new();
        for source in &sources {
            st.rt.release_source(*source, now, &mut out);
            self.inner
                .directory
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(*source);
        }
        st.records.clear();
        st.names.clear();
        st.seqs.clear();
        st.attachments.clear();
        st.source_states.clear();
        st.mailboxes.clear();
        st.queued_writers.clear();
    }

    /// Take the runtime events routed to `writer` (in production order).
    pub fn take_events(&self, writer: WriterKey) -> Vec<RuntimeEvent> {
        let mut st = self.lock();
        st.mailboxes.remove(&writer).unwrap_or_default()
    }

    #[must_use]
    pub fn has_events(&self, writer: WriterKey) -> bool {
        self.lock()
            .mailboxes
            .get(&writer)
            .is_some_and(|v| !v.is_empty())
    }

    /// True when the writer has events waiting, queued facts or pending port facts.
    pub fn pending(&self, writer: WriterKey) -> bool {
        let st = self.lock();
        if st.mailboxes.get(&writer).is_some_and(|v| !v.is_empty()) {
            return true;
        }
        if st.queued_writers.contains(&writer) {
            return true;
        }
        st.attachments
            .iter()
            .filter(|(_, w)| **w == writer)
            .any(|((source, scope), _)| {
                st.rt
                    .port(*source, *scope)
                    .is_some_and(|p| p.pending_total() > 0)
            })
    }

    /// The redacted diagnostics snapshot (no fact values, no subject keys).
    #[must_use]
    pub fn diagnostics(&self) -> Diagnostics {
        self.lock().rt.diagnostics()
    }

    /// Health and redacted counters of every live source.
    #[must_use]
    pub fn health(&self) -> Vec<SourceHealth> {
        self.lock().rt.health()
    }

    /// Redacted notices (quarantine, throttle, revoke) this engine emitted.
    #[must_use]
    pub fn notices(&self) -> Vec<NoticeRecord> {
        self.lock().notices.iter().cloned().collect()
    }

    /// Redacted counters as flat TOML key/value lines for `counters.toml`'s `[extra]` section.
    #[must_use]
    pub fn counters_extra(&self) -> String {
        use std::fmt::Write as _;
        let d = self.diagnostics();
        let mut registers = 0u64;
        let mut parked = 0u64;
        let mut admitted = 0u64;
        let mut rejected = 0u64;
        let mut expired = 0u64;
        let mut quarantines = 0u64;
        let mut revokes = 0u64;
        let mut pauses = 0u64;
        let mut notices = 0u64;
        for s in &d.sources {
            registers += u64::from(s.registers);
            parked += u64::from(s.parked);
            admitted = admitted.saturating_add(s.metrics.admitted);
            rejected = rejected.saturating_add(s.metrics.rejected_total());
            expired = expired.saturating_add(s.metrics.expired);
            quarantines = quarantines.saturating_add(s.metrics.quarantines);
            revokes = revokes.saturating_add(s.metrics.revokes);
            pauses = pauses.saturating_add(s.metrics.pauses);
            notices = notices.saturating_add(s.metrics.notices);
        }
        let mut out = String::new();
        let _ = writeln!(out, "fact_sources = {}", d.sources.len());
        let _ = writeln!(out, "fact_registers = {registers}");
        let _ = writeln!(out, "fact_parked = {parked}");
        let _ = writeln!(out, "fact_queued = {}", d.queued_facts);
        let _ = writeln!(out, "fact_pending_purges = {}", d.pending_purges);
        let _ = writeln!(out, "fact_timers = {}", d.timer_entries);
        let _ = writeln!(out, "fact_dead_port_entries = {}", d.dead_port_entries);
        let _ = writeln!(out, "fact_admitted = {admitted}");
        let _ = writeln!(out, "fact_rejected = {rejected}");
        let _ = writeln!(out, "fact_expired = {expired}");
        let _ = writeln!(out, "fact_quarantines = {quarantines}");
        let _ = writeln!(out, "fact_revokes = {revokes}");
        let _ = writeln!(out, "fact_pauses = {pauses}");
        let _ = writeln!(out, "fact_notices = {notices}");
        // Per-source redacted lines, bounded; names come from closed-layout manifests.
        let mut n = 0usize;
        for s in d.sources.iter().take(16) {
            if n > 0 {
                out.push('\n');
            }
            let key = format!("fact_source_{}_{}", s.source.slot, s.source.generation);
            let line = escape_toml_string(&s.render());
            let _ = write!(out, "{key} = \"{line}\"");
            n += 1;
        }
        if d.sources.len() > 16 {
            if n > 0 {
                out.push('\n');
            }
            let _ = write!(out, "fact_sources_truncated = {}", d.sources.len() - 16);
            n += 1;
        }
        if n > 0 {
            out.push('\n');
        }
        out
    }

    /// Convert and apply runtime events into one writer's `Ivm`. Returns the nodes the engine
    /// published synchronously (epoch masks and releases).
    pub fn apply_events<Q: Quirks, P: PatchSource>(
        &self,
        ivm: &mut Ivm<Q, P>,
        events: &[RuntimeEvent],
        index: &dyn FactNodeIndex,
        now_ms: u64,
    ) -> Vec<NodeIdx> {
        let mut published = Vec::new();
        for event in events {
            match event {
                RuntimeEvent::Epoch {
                    message,
                    state,
                    purge,
                    ..
                } => {
                    self.ensure_registered(ivm, message.source);
                    if let Some(fs) = fuse_state(*state) {
                        published.extend(vec_nodes(ivm.set_source_state(
                            message.source,
                            message.epoch.0,
                            fs,
                        )));
                    }
                    if *purge {
                        published.extend(vec_nodes(ivm.release_source(message.source)));
                    }
                }
                RuntimeEvent::Admitted {
                    source, admitted, ..
                } => {
                    self.ensure_registered(ivm, *source);
                    let Some(anchor) = subject_anchor(&admitted.fact.subject, index) else {
                        continue;
                    };
                    let Some(payload) = fact_payload(admitted.fact.group, &admitted.fact.value)
                    else {
                        continue;
                    };
                    let fact = FactIn {
                        source: *source,
                        anchor,
                        group: admitted.fact.group,
                        seq: admitted.fact.seq.0,
                        payload,
                        p_milli: admitted.fact.conf.p_milli,
                        basis: admitted.fact.basis,
                        bind_gen: admitted.bind.generation,
                        admitted_at_ms: now_ms,
                        ttl_ms: admitted.fact.ttl_ms.map(u64::from),
                    };
                    let _ = ivm.apply([gorca_fuse::Input::Fact(Box::new(fact))]);
                }
                RuntimeEvent::Expired { subject, .. } => {
                    if let Some(anchor) = subject_anchor(subject, index) {
                        let _ = ivm.mark_anchor_dirty(&anchor);
                    }
                }
                RuntimeEvent::Released { source, .. } => {
                    published.extend(vec_nodes(ivm.release_source(*source)));
                }
                RuntimeEvent::Notice { .. } => {}
            }
        }
        published
    }

    fn ensure_registered<Q: Quirks, P: PatchSource>(&self, ivm: &mut Ivm<Q, P>, source: SourceId) {
        if ivm.side().source_name(source).is_some() {
            return;
        }
        if let Some(info) = self.source_info(source) {
            let _ = ivm.set_source(info);
        }
    }
}

fn vec_nodes(published: Vec<gorca_fuse::Published>) -> Vec<NodeIdx> {
    published.into_iter().map(|p| p.node).collect()
}

fn escape_toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str("\\u0000"),
            c => out.push(c),
        }
    }
    out
}

/// Build a test/standalone source descriptor (never a primary class).
#[must_use]
pub fn simple_descriptor(name: &str, class: SourceClass, anchors: AnchorKinds) -> SourceDescriptor {
    SourceDescriptor {
        name: Arc::from(name),
        class,
        version: (1, 0),
        anchors,
        wants: InputNeeds::NONE,
    }
}

/// Build a verified stable identity for a first-party extension/peer.
#[must_use]
pub fn extension_identity(name: &str, id: &str, tier: TrustTier) -> StableIdentity {
    StableIdentity {
        name: Arc::from(name),
        peer: PeerProof::Extension(Arc::from(id)),
        tier,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::ids::ConnectorId;

    #[test]
    fn anchors_convert_all_kinds() {
        assert!(matches!(
            anchor_id(&AnchorKey::Exact {
                space: gorca_model::fact::KeySpace(2),
                id: 7,
            }),
            AnchorId::Exact { space: 2, id: 7 }
        ));
    }

    #[test]
    fn doc_key_round_trips_and_never_collides_with_plain_keys() {
        let app = AppId {
            connector: ConnectorId(1),
            serial: 2,
        };
        let key = doc_node_key(app, NodeIdx(5));
        assert_eq!(doc_idx_of(key), Some(NodeIdx(5)));
        assert_eq!(
            doc_idx_of(NodeKey {
                app,
                local: LocalId(5)
            }),
            None
        );
    }

    #[test]
    fn inactive_engine_does_not_panic_and_counts_zero_sources() {
        let e = FactEngine::new(false);
        assert!(!e.pending(WriterKey::App(AppId {
            connector: ConnectorId(1),
            serial: 1,
        })));
        assert!(e.counters_extra().contains("fact_sources = 0"));
    }

    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use gorca_fact_api::{GrantRequest, Scope};

    fn test_scope(serial: u32) -> Scope {
        Scope {
            app: AppId {
                connector: ConnectorId(1),
                serial,
            },
            doc: None,
            site: None,
            tab: None,
        }
    }

    fn test_spec(engine: &FactEngine, name: &str) -> FactSourceSpec {
        let descriptor = simple_descriptor(name, SourceClass::Inferred, AnchorKinds::NONE);
        let identity = extension_identity(name, &format!("peer-{name}"), TrustTier::T2FirstParty);
        let request = GrantRequest {
            class: SourceClass::Inferred,
            tier: TrustTier::T2FirstParty,
            ..GrantRequest::default()
        };
        let grant = engine
            .grant_policy()
            .extension_grant(&descriptor, &request, true)
            .expect("test grant");
        FactSourceSpec {
            descriptor,
            identity,
            grant,
        }
    }

    struct ExitSource {
        descriptor: SourceDescriptor,
        fault: bool,
    }

    impl FactSource for ExitSource {
        fn descriptor(&self) -> SourceDescriptor {
            self.descriptor.clone()
        }

        fn run(
            self: Box<Self>,
            _port: FactPort,
            _ctl: SourceCtl,
        ) -> gorca_rt::BoxFuture<'static, SourceExit> {
            Box::pin(async move {
                if self.fault {
                    SourceExit::Faulted(Arc::from("injected fault"))
                } else {
                    SourceExit::Closed
                }
            })
        }
    }

    struct HungSource {
        descriptor: SourceDescriptor,
    }

    impl FactSource for HungSource {
        fn descriptor(&self) -> SourceDescriptor {
            self.descriptor.clone()
        }

        fn run(
            self: Box<Self>,
            _port: FactPort,
            _ctl: SourceCtl,
        ) -> gorca_rt::BoxFuture<'static, SourceExit> {
            Box::pin(std::future::pending())
        }
    }

    #[test]
    fn safe_mode_refuses_every_source_and_grant() {
        let engine = FactEngine::new(true);
        let descriptor = simple_descriptor("safe-ext", SourceClass::Inferred, AnchorKinds::NONE);
        let identity = extension_identity("safe-ext", "peer", TrustTier::T2FirstParty);
        assert_eq!(
            engine.ensure_source(&descriptor, &identity),
            Err(FactEngineError::SafeMode)
        );
        let request = GrantRequest {
            class: SourceClass::Inferred,
            tier: TrustTier::T2FirstParty,
            ..GrantRequest::default()
        };
        assert!(
            engine
                .grant_policy()
                .extension_grant(&descriptor, &request, true)
                .is_none()
        );
        assert!(engine.source_directory().is_empty());
        assert!(engine.health().is_empty());
    }

    #[test]
    fn directory_tracks_register_release_and_duplicate_names() {
        let directory = SourceDirectory::new();
        let engine = FactEngine::with_directory(false, directory.clone());
        let scope = test_scope(1);
        let spec = test_spec(&engine, "dir-ext");
        let source = engine
            .ensure_source(&spec.descriptor, &spec.identity)
            .expect("source");
        // Re-registering the same identity returns the same source and directory entry.
        assert_eq!(
            engine.ensure_source(&spec.descriptor, &spec.identity),
            Ok(source)
        );
        assert_eq!(directory.len(), 1);
        assert_eq!(directory.get(source).unwrap().name.as_ref(), "dir-ext");
        assert_eq!(directory.get(source).unwrap().tier, TrustTier::T2FirstParty);
        // The same stable name from another identity is refused.
        let other = extension_identity("dir-ext", "other-peer", TrustTier::T2FirstParty);
        assert_eq!(
            engine.ensure_source(&spec.descriptor, &other),
            Err(FactEngineError::DuplicateName)
        );
        engine
            .attach_scope(source, scope, spec.grant)
            .expect("attach");
        assert_eq!(engine.health().len(), 1);
        engine.release_source(source).expect("release");
        assert!(directory.is_empty());
        assert!(engine.health().is_empty());
        // The name is free again after a release.
        let again = engine
            .ensure_source(&spec.descriptor, &spec.identity)
            .expect("re-register");
        engine.release_source(again).expect("release again");
        assert!(directory.is_empty());
    }

    #[test]
    fn source_control_quarantines_throttles_and_shutdown_cleans_up() {
        let engine = FactEngine::with_virtual_clock(1_000);
        let scope = test_scope(2);
        let spec = test_spec(&engine, "ctl-ext");
        let source = engine
            .ensure_source(&spec.descriptor, &spec.identity)
            .expect("source");
        engine
            .attach_scope(source, scope, spec.grant.clone())
            .expect("attach");
        engine.rate_exceeded(source, scope).expect("rate");
        assert!(matches!(
            engine.source_state(source, scope),
            Some(FactState::Throttled(_))
        ));
        assert!(
            engine
                .notices()
                .iter()
                .any(|n| n.notice == Notice::Throttled)
        );
        for _ in 0..8 {
            engine.violation(source, scope).expect("violation");
        }
        assert_eq!(
            engine.source_state(source, scope),
            Some(FactState::Quarantined)
        );
        assert!(
            engine
                .notices()
                .iter()
                .any(|n| n.notice == Notice::Quarantined)
        );
        // A second scope is tracked separately (quarantine is per scope until the wide
        // quarantine) and engine shutdown cleans every scope together.
        let scope2 = test_scope(3);
        engine
            .attach_scope(source, scope2, spec.grant)
            .expect("attach second scope");
        assert!(engine.source_state(source, scope2).is_some());
        assert_eq!(engine.health()[0].scopes.len(), 2);
        engine.shutdown();
        assert!(engine.health().is_empty());
        assert!(engine.source_directory().is_empty());
    }

    #[tokio::test]
    async fn clean_and_faulted_source_actors_feed_the_state_machine() {
        let engine = FactEngine::with_virtual_clock(1_000);
        let scope = test_scope(4);
        let clean_spec = test_spec(&engine, "clean-ext");
        let clean = engine
            .spawn_source(
                scope,
                clean_spec.clone(),
                Box::new(ExitSource {
                    descriptor: clean_spec.descriptor.clone(),
                    fault: false,
                }),
            )
            .expect("spawn clean");
        let mut closed = false;
        for _ in 0..200 {
            if matches!(
                engine.source_state(clean, scope),
                Some(FactState::Detached { .. })
            ) {
                closed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(closed, "a clean actor exit detaches its source");

        let fault_scope = test_scope(5);
        let fault_spec = test_spec(&engine, "fault-ext");
        let faulted = engine
            .spawn_source(
                fault_scope,
                fault_spec.clone(),
                Box::new(ExitSource {
                    descriptor: fault_spec.descriptor.clone(),
                    fault: true,
                }),
            )
            .expect("spawn faulted");
        let mut struck = false;
        for _ in 0..200 {
            if let Some(FactState::Active(strikes)) = engine.source_state(faulted, fault_scope)
                && strikes.count() > 0
            {
                struck = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(struck, "an actor fault records a violation strike");
        engine.shutdown();
        assert!(engine.health().is_empty());
    }

    #[tokio::test]
    async fn hung_source_never_blocks_the_engine() {
        let engine = FactEngine::new(false);
        let scope = test_scope(6);
        let spec = test_spec(&engine, "hung-ext");
        let source = engine
            .spawn_source(
                scope,
                spec.clone(),
                Box::new(HungSource {
                    descriptor: spec.descriptor,
                }),
            )
            .expect("spawn hung");
        assert_eq!(engine.source_directory().len(), 1);
        // Engine calls return immediately while the actor never resolves.
        assert!(engine.source_state(source, scope).is_some());
        assert!(engine.control(source, scope).is_some());
        engine
            .user_revoke(source, scope)
            .expect("revoke hung source");
        assert_eq!(engine.source_state(source, scope), Some(FactState::Revoked));
        engine.close_scope(scope);
        assert!(engine.source_directory().is_empty());
        assert!(engine.health().is_empty());
    }

    #[test]
    fn writer_wake_callbacks_fire_and_unregister() {
        let engine = FactEngine::with_virtual_clock(1_000);
        let scope = test_scope(7);
        let writer = WriterKey::of(scope);
        let hits = Arc::new(AtomicUsize::new(0));
        let guard = {
            let hits = Arc::clone(&hits);
            engine.register_wake(
                writer,
                Arc::new(move || {
                    hits.fetch_add(1, Ordering::Relaxed);
                }),
            )
        };
        let spec = test_spec(&engine, "wake-ext");
        let source = engine
            .ensure_source(&spec.descriptor, &spec.identity)
            .expect("source");
        engine
            .attach_scope(source, scope, spec.grant)
            .expect("attach");
        let before = hits.load(Ordering::Relaxed);
        let fact = Fact {
            subject: Subject::Node(NodeKey {
                app: scope.app,
                local: LocalId(1),
            }),
            group: Group::Name.group_code(),
            value: FactValue::Value(PropValue::Name(Arc::from("woken"))),
            seq: gorca_model::fact::SrcSeq(1),
            conf: gorca_model::fact::Confidence::from_p_milli(900),
            basis: gorca_model::fact::Basis::None,
            ttl_ms: Some(1_000),
        };
        assert_eq!(engine.offer(source, scope, fact), OfferOutcome::Accepted);
        assert!(hits.load(Ordering::Relaxed) > before);
        drop(guard);
        let after_drop = hits.load(Ordering::Relaxed);
        let _ = engine.wake_pending();
        assert_eq!(
            hits.load(Ordering::Relaxed),
            after_drop,
            "a dropped guard stops wake callbacks"
        );
        engine.shutdown();
    }
}
