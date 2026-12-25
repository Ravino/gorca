// SPDX-License-Identifier: GPL-3.0-or-later
//! The app actor's `FUSE` writer (M22a-C1b, ADR-0022 section 2.11, ADR-0024 section 2.2): the
//! registers and the incremental fusion engine of one application, fed from the normalised source
//! records the connector put on its snapshots.
//!
//! # Off the key path
//!
//! Applying a reply to the mirror only *queues* the snapshots that carry a record (an `Arc`
//! clone each). The registers are written, the dirty nodes fused and the fused entries attached
//! to the mirror's snapshots by [`FuseWriter::step`], which the actor runs **after** it routed
//! the pump's events, under a time budget (the focus chain first: the engine's priority classes).
//! What does not fit stays queued or dirty for the next step. Nothing here waits on the
//! application, and speech does not read this entry yet (dual-carry): the web overlay of the Reader
//! reads the document actor's entries (`NodeData::sem`), the presenter switches in M22b.
//!
//! The entry attached to a snapshot is read through [`gorca_fuse::Ivm::entry_view`], never the
//! unmasked one (ADR-0024 review: a silenced source must not leak through the cache).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gorca_fact_api::{SliceBudget, WriterKey};
use gorca_fuse::{
    Budget, Input, Ivm, NoPatches, NodeIdx, PiData, PrimarySlot, Profile, QuirkSet, Rules, Val,
    Write, parse_inexpressible, parse_pi,
};
use gorca_mirror::MirrorWriter;
use gorca_model::sem::SemEntry;
use gorca_model::sem::{Group, SemRole, SemText, SrcRecord};
use gorca_model::{AppId, ConnectorId, NodeKey, NodeSnapshot, PropMask, SemTables};

use crate::fact_runtime::{FactNodeIndex, FactRuntime, WriterLookup, app_scope};
use crate::plugin_port::{
    PluginBridge, PluginService, PluginSources, Row, ScopeSpec, Tree, now_ns,
};

/// Snapshots waiting to be written into the registers. A flood beyond this drops the **oldest**
/// (the newer content supersedes it anyway); the dropped nodes simply carry no fused entry.
const QUEUE_CAP: usize = 8192;
/// Bytes of snapshots waiting to be written (mirror accounting, `node_bytes`): a hostile app's
/// long names must not grow what the writer holds beyond a bound of its own.
const QUEUE_BYTES: usize = 32 << 20;
/// Bytes of source records waiting for their entry (they outlive a replaced mirror snapshot).
const AWAITING_BYTES: usize = 32 << 20;
/// Bytes the engine's registers may hold (strings plus a fixed share per node) before it is
/// rebuilt, next to the node-count bound.
const ENGINE_BYTES: usize = 96 << 20;
/// Fixed register bytes charged per engine node.
const NODE_FIXED: usize = 256;
/// Fused entries waiting to be attached to the mirror.
const AWAITING_CAP: usize = 8192;
/// Entries examined per step when the engine still has dirty nodes.
const AWAITING_SCAN: usize = 256;
/// Nodes the engine is asked to hold: the mirror's cap plus the slack of tombstoned and evicted
/// keys it has not heard of. Beyond it the engine is rebuilt (the mirror evicts silently).
const MAX_NODES: usize = gorca_mirror::limits::MAX_MIRROR_NODES + 4096;
/// Property-event invalidations kept waiting; beyond it an arbitrary waiting one (not the oldest) is dropped to
/// make room (the mirror still marks those snapshots stale, only the entry's `stale` mask is
/// lost for them).
const INVAL_CAP: usize = 4096;
/// Nodes of a whole-application invalidation marked per step.
const INVAL_SWEEP_CHUNK: usize = 512;
/// Children waiting for a parent the engine does not hold yet. Beyond it the list is dropped (the
/// children simply stay roots, which only costs them a content-named parent).
const ORPHAN_CAP: usize = 4096;
/// Longest chain of ancestors handed to the engine as the focus chain.
const FOCUS_CHAIN: usize = 64;
/// Fusions a step makes even when its time is spent (the focus chain comes first).
const FLOOR_FUSIONS: usize = 4;
/// Default time budget of one [`FuseWriter::step`].
pub(super) const STEP_BUDGET: Duration = Duration::from_micros(200);

/// Counters of one writer (relaxed atomics: diagnostics and tests, never control flow).
#[derive(Debug, Default)]
pub struct FuseStats {
    /// Snapshots queued for fusion.
    pub queued: AtomicU64,
    /// Queued snapshots dropped because the queue was full.
    pub dropped: AtomicU64,
    /// Snapshots written into the registers.
    pub applied: AtomicU64,
    /// Fused entries attached to the mirror.
    pub attached: AtomicU64,
    /// Entries of snapshots that already carried one, replaced by a re-fused one (a content-named
    /// parent, a node a property event made stale).
    pub refreshed: AtomicU64,
    /// Waiting invalidations dropped because too many were waiting.
    pub inval_dropped: AtomicU64,
    /// Entries the mirror refused (the snapshot was replaced, evicted, or the budget was full).
    pub attach_missed: AtomicU64,
    /// Times the engine was rebuilt because it held more nodes than the mirror can.
    pub resets: AtomicU64,
    /// `step` calls that left work behind.
    pub carried: AtomicU64,
}

/// A plain copy of [`FuseStats`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FuseStatsView {
    pub queued: u64,
    pub dropped: u64,
    pub applied: u64,
    pub attached: u64,
    pub refreshed: u64,
    pub inval_dropped: u64,
    pub attach_missed: u64,
    pub resets: u64,
    pub carried: u64,
}

impl FuseStats {
    pub fn view(&self) -> FuseStatsView {
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        FuseStatsView {
            queued: g(&self.queued),
            dropped: g(&self.dropped),
            applied: g(&self.applied),
            attached: g(&self.attached),
            refreshed: g(&self.refreshed),
            inval_dropped: g(&self.inval_dropped),
            attach_missed: g(&self.attach_missed),
            resets: g(&self.resets),
            carried: g(&self.carried),
        }
    }
}

fn bump(a: &AtomicU64, n: u64) {
    a.fetch_add(n, Ordering::Relaxed);
}

/// The registers' view of a record: one write per group the record has an opinion on (the
/// `known` mask: an unfetched group writes nothing, so it never overwrites an older observation).
/// An empty name or description, a zero level and a missing position or grid are `Absent`.
pub fn writes_of(rec: &SrcRecord) -> impl Iterator<Item = Write> + '_ {
    let s = &rec.sem;
    Group::ALL
        .iter()
        .filter(|g| rec.known.has(**g))
        .map(move |g| match g {
            Group::Role => Write::Val(Val::Role(s.role)),
            Group::Name => match &rec.name {
                Some(n) if !n.is_empty() => Write::Val(Val::Name(Arc::clone(n))),
                Some(_) | None => Write::Absent(Group::Name),
            },
            Group::Description => match s.description() {
                Some(d) if !d.is_empty() => Write::Val(Val::Description(Arc::from(d))),
                Some(_) | None => Write::Absent(Group::Description),
            },
            Group::Check => Write::Val(Val::Check(s.check)),
            Group::Press => Write::Val(Val::Press(s.press)),
            Group::Expand => Write::Val(Val::Expand(s.expand)),
            Group::Select => Write::Val(Val::Select(s.select)),
            Group::Current => Write::Val(Val::Current(s.current)),
            Group::Invalid => Write::Val(Val::Invalid(s.invalid)),
            Group::Popup => Write::Val(Val::Popup(s.popup)),
            Group::Avail => Write::Val(Val::Avail(s.avail)),
            Group::Flags => Write::Val(Val::Flags(s.flags)),
            Group::Level if s.level == 0 => Write::Absent(Group::Level),
            Group::Level => Write::Val(Val::Level(s.level)),
            Group::SetPos => s
                .pos
                .map_or(Write::Absent(Group::SetPos), |p| Write::Val(Val::SetPos(p))),
            Group::Grid => s
                .grid
                .map_or(Write::Absent(Group::Grid), |p| Write::Val(Val::Grid(p))),
            Group::Live => Write::Val(Val::Live(s.live)),
            Group::Orientation => Write::Val(Val::Orientation(s.orientation)),
            Group::Sort => Write::Val(Val::Sort(s.sort)),
            Group::RoleDescription
            | Group::Placeholder
            | Group::KeyShortcuts
            | Group::ValueText
            | Group::ErrorText
            | Group::NameFrom => gorca_fuse::rare_write(s, *g).unwrap_or(Write::Absent(*g)),
            Group::ContentDescriptionAnnotation | Group::ContentImageAltAnnotation => {
                Write::Absent(*g)
            }
        })
}

struct Queued {
    bytes: usize,
    snap: Arc<NodeSnapshot>,
    seq: u64,
}

struct Awaiting {
    bytes: usize,
    key: NodeKey,
    idx: NodeIdx,
    rec: Arc<SrcRecord>,
}

/// The app actor's plugin scope (M18a): the service, the identity the scope opens for, and the
/// open bridge with its engine sources.
struct AppPlugins {
    service: Arc<dyn PluginService>,
    scope: ScopeSpec,
    open: Option<(PluginBridge, PluginSources)>,
}

/// One fused engine node: its model key, the engine parent link (once the parent fused) and the
/// snapshot parent key the source reported. The snapshot parent is kept even while the parent
/// is unfused, so X-10 private-window ancestry can be walked through fused descendants.
/// `parent_known` records that some snapshot of this node carried `PropMask::PARENT`: a reply
/// without it (a focus or `LIGHT` fetch never asked for the parent) must not erase the known
/// parent, and a node whose ancestry was never resolved stays opaque to third parties (M2-2).
#[derive(Clone, Copy)]
struct FusedNode {
    key: NodeKey,
    parent: Option<NodeIdx>,
    snap_parent: Option<NodeKey>,
    parent_known: bool,
}

/// The engine's structure as the plugin snapshot reads it (S0 structure only, PF-2).
struct IvmTree<'a>(&'a Ivm<QuirkSet, NoPatches>);

impl Tree for IvmTree<'_> {
    fn parent(&self, n: u32) -> Option<u32> {
        self.0.parent(NodeIdx(n)).map(|p| p.0)
    }
    fn children(&self, n: u32) -> Vec<u32> {
        self.0.children(NodeIdx(n)).iter().map(|c| c.0).collect()
    }
}

/// The S0 row of a snapshot: the observed record and neutral attributes, never a fused entry.
fn row_of(snap: &NodeSnapshot, rec: &SrcRecord) -> Row {
    Row::from_record(snap, rec)
}

/// The attribute-derived fields of a node's last row, preserved across partial replies that
/// omit `ATTRS` or the `AccessibleId` property (M3-3). Dense by `NodeIdx`.
#[derive(Clone, Default)]
struct RowAttrs {
    tag: Option<Arc<str>>,
    class: Option<Arc<str>>,
    aria_role: Option<Arc<str>>,
    dom_id: Option<Arc<str>>,
    /// Sequence of the reply that wrote these fields; an invalidation at a newer sequence
    /// clears the fields it names (R3-S1).
    seq: u64,
}

/// Is `role` an embedded-document boundary (ADR-0031 SC-5, AS-3)? `Document` covers the
/// AT-SPI `DocumentFrame` (raw role 82) and the other document roles (M2-1), `DocumentWeb` the
/// web document and `Iframe` an internal frame.
fn is_document_boundary_role(role: SemRole) -> bool {
    matches!(
        role,
        SemRole::Document | SemRole::DocumentWeb | SemRole::Iframe
    )
}

/// The engine and its bookkeeping for one application.
// Independent one-shot flags (focus dirty, X-5 force secret, Shell prompt scope, prompt recheck).
#[allow(clippy::struct_excessive_bools)]
pub(super) struct FuseWriter {
    ivm: Ivm<QuirkSet, NoPatches>,
    tables: Option<SemTables>,
    index: HashMap<NodeKey, NodeIdx>,
    /// Dense, indexed by `NodeIdx`: the key, engine parent and snapshot parent of every live
    /// engine node.
    nodes: Vec<Option<FusedNode>>,
    free: Vec<u32>,
    queue: VecDeque<Queued>,
    awaiting: VecDeque<Awaiting>,
    queue_bytes: usize,
    awaiting_bytes: usize,
    engine_bytes: usize,
    /// Register bytes charged per engine node, by `NodeIdx`.
    reg_bytes: Vec<u32>,
    /// Children whose parent was not in the engine yet, by the parent's key: the parent adopts
    /// them when its own snapshot arrives (`Ivm::reparent`), so a content name sees its children
    /// whatever the order the replies came in. Bounded by [`ORPHAN_CAP`].
    orphans: HashMap<NodeKey, Vec<NodeKey>>,
    orphan_count: usize,
    /// Property-event invalidations waiting to be written (newest sequence per node), and the
    /// sweep of a whole-application invalidation: `(seq, nodes still to mark)`.
    pending_inval: HashMap<NodeKey, (u64, PropMask)>,
    inval_sweep: Option<(u64, Vec<NodeIdx>)>,
    focus: Option<NodeKey>,
    focus_dirty: bool,
    plugins: Option<AppPlugins>,
    /// X-5 sensitive application: every record written into the engine carries
    /// `SemFlags::SECRET`, so its fused entry is secret even when a snapshot was not cloned.
    force_secret: bool,
    /// X-6 structural detection: password nodes, modal dialogs and the modal dialogs proven to
    /// contain a password (their whole subtree is marked secret, sticky).
    password_nodes: HashSet<NodeIdx>,
    modal_dialogs: HashSet<NodeIdx>,
    modal_roots: HashSet<NodeIdx>,
    /// Every dialog/alert dialog and window currently in the engine: under a verified Shell a
    /// dialog, or a nested window, containing a password is an X-6 prompt root even without the
    /// AT-SPI `modal` state (the real Shell polkit/unlock shapes).
    prompt_dialogs: HashSet<NodeIdx>,
    prompt_windows: HashSet<NodeIdx>,
    /// ADR-0002 X-10: private/incognito browser window frames (NodeKeys) whose whole subtree
    /// is secret, sticky across resets and future snapshots.
    private_windows: HashSet<NodeKey>,
    /// The application root announced by `AppInfo.root`: only this node may be treated as
    /// parentless without a `PropMask::PARENT`-carrying snapshot (M2-2 fail closed).
    app_root: Option<NodeKey>,
    /// ADR-0031 SC-5 / AS-3: embedded document roots (Document, DocumentWeb, Iframe) in this
    /// application tree; their subtrees are Boundary::Document, opaque to third parties.
    document_boundaries: HashSet<NodeIdx>,
    /// Nodes opaque to third parties: document subtrees and nodes whose snapshot ancestry is
    /// not yet known to be outside a document boundary (fail closed until the chain resolves,
    /// M2-2). Incrementally maintained; `opaque_added`/`opaque_removed` are the deltas handed to
    /// the bridge (SF-6).
    opaque_nodes: HashSet<NodeIdx>,
    opaque_added: crate::plugin_port::FastSet<u32>,
    opaque_removed: crate::plugin_port::FastSet<u32>,
    /// The attribute-derived fields of each node's last row, preserved across partial replies
    /// (M3-3), dense by `NodeIdx`.
    row_attrs: Vec<Option<RowAttrs>>,
    /// A terminal node was seen in this application: sticky, no third-party plugin runs here
    /// (AP-3, SS-5 deferred).
    terminal_seen: bool,
    /// A private window was marked (or the engine rebuilt): rescans the known subtrees.
    private_dirty: bool,
    /// Private nodes whose existing children appeared before the mark: mark these subtrees.
    private_dirty_roots: Vec<NodeIdx>,
    /// The application is the verified Shell (its `Appeared` identity said so).
    shell_prompt: bool,
    /// `shell_prompt` changed: re-run X-6 detection over the existing tree on the next step.
    prompt_recheck: bool,
    /// X-6 marked at least one entry SECRET since the app actor last revoked derived previews.
    x6_marked: bool,
    last_seq: u64,
    /// The M23-0 fact runtime this writer pumps (the shared core engine, or a standalone one for
    /// direct writer tests).
    facts: FactRuntime,
    fact_writer: WriterKey,
    stats: Arc<FuseStats>,
}

/// The standalone app scope of a directly constructed writer (tests, `fuse_snapshots`); real
/// app actors install the core's engine and their own `app_scope`.
const STANDALONE_APP: AppId = AppId {
    connector: ConnectorId(0),
    serial: 0,
};

/// The app writer's node-index view for fact admission (`FactNodeIndex` over its dense table).
struct AppNodeIndex<'a> {
    index: &'a HashMap<NodeKey, NodeIdx>,
    nodes: &'a [Option<FusedNode>],
    sensitive: bool,
}

impl FactNodeIndex for AppNodeIndex<'_> {
    fn key_of(&self, idx: NodeIdx) -> Option<NodeKey> {
        self.nodes
            .get(idx.0 as usize)
            .and_then(Option::as_ref)
            .map(|node| node.key)
    }

    fn idx_of(&self, key: NodeKey) -> Option<NodeIdx> {
        self.index.get(&key).copied()
    }

    fn sensitive_all(&self) -> bool {
        self.sensitive
    }
}

impl std::fmt::Debug for FuseWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FuseWriter")
            .field("nodes", &self.index.len())
            .field("queued", &self.queue.len())
            .field("awaiting", &self.awaiting.len())
            .finish_non_exhaustive()
    }
}

/// The engine for one profile. A table that does not load is a build defect (they are embedded
/// and tested); the default profile and no rules are the safe answer.
fn build_ivm(tables: Option<SemTables>) -> Ivm<QuirkSet, NoPatches> {
    let mut profile = Profile::new(&[PrimarySlot::P0], Rules::aria());
    let mut quirks = QuirkSet::default();
    if let Some(t) = tables {
        match load(t, &mut profile) {
            Ok(q) => quirks = q,
            Err(e) => {
                tracing::error!(profile = t.name, error = %e, "source-profile tables do not load");
                profile = Profile::new(&[PrimarySlot::P0], Rules::aria());
            }
        }
    }
    let mut ivm = Ivm::new(profile, quirks, NoPatches);
    // Production only: tests and replays keep the drain purely work-based (the published stream
    // is the same either way).
    if !cfg!(test) {
        ivm.set_sync_valve(Some(gorca_fuse::SYNC_WALL_VALVE));
    }
    ivm
}

fn load(t: SemTables, profile: &mut Profile) -> Result<QuirkSet, gorca_fuse::QuirkError> {
    let pi: PiData = parse_pi(t.pi)?;
    pi.apply(profile);
    profile.inexpressible = parse_inexpressible(t.inexpressible)?;
    let q = QuirkSet::parse(t.quirks)?;
    q.validate_against(profile.inexpressible)?;
    Ok(q)
}

impl FuseWriter {
    pub(super) fn new(tables: Option<SemTables>) -> FuseWriter {
        let facts = FactRuntime::standalone(app_scope(STANDALONE_APP));
        let fact_writer = WriterKey::of(facts.scope);
        FuseWriter {
            ivm: build_ivm(tables),
            tables,
            index: HashMap::new(),
            nodes: Vec::new(),
            free: Vec::new(),
            queue: VecDeque::new(),
            awaiting: VecDeque::new(),
            queue_bytes: 0,
            awaiting_bytes: 0,
            engine_bytes: 0,
            reg_bytes: Vec::new(),
            orphans: HashMap::new(),
            orphan_count: 0,
            pending_inval: HashMap::new(),
            inval_sweep: None,
            focus: None,
            focus_dirty: false,
            plugins: None,
            force_secret: false,
            password_nodes: HashSet::new(),
            modal_dialogs: HashSet::new(),
            modal_roots: HashSet::new(),
            prompt_dialogs: HashSet::new(),
            prompt_windows: HashSet::new(),
            private_windows: HashSet::new(),
            app_root: None,
            document_boundaries: HashSet::new(),
            opaque_nodes: HashSet::new(),
            opaque_added: crate::plugin_port::FastSet::default(),
            opaque_removed: crate::plugin_port::FastSet::default(),
            row_attrs: Vec::new(),
            terminal_seen: false,
            private_dirty: false,
            private_dirty_roots: Vec::new(),
            shell_prompt: false,
            prompt_recheck: false,
            x6_marked: false,
            last_seq: 0,
            facts,
            fact_writer,
            stats: Arc::new(FuseStats::default()),
        }
    }

    /// A writer whose fact runtime is pinned to the app's scope (one app actor).
    pub(super) fn with_app(app: AppId, tables: Option<SemTables>) -> FuseWriter {
        let mut w = FuseWriter::new(tables);
        w.set_fact_runtime(FactRuntime::standalone(app_scope(app)));
        w
    }

    /// Replace the writer's fact runtime with the core's shared engine and its app scope.
    pub(super) fn set_fact_runtime(&mut self, facts: FactRuntime) {
        self.fact_writer = WriterKey::of(facts.scope);
        self.facts = facts;
    }

    /// The actor is ending: drop the scope's sources and queued events from the shared engine.
    pub(super) fn close_fact_scope(&mut self) {
        if let Some((bridge, mut sources)) = self.plugins.as_mut().and_then(|p| p.open.take()) {
            let _ = bridge;
            sources.release();
        }
        self.facts.engine.close_scope(self.facts.scope);
        self.fact_writer = WriterKey::of(self.facts.scope);
    }

    /// Mark every record of this application secret (X-5).
    pub(super) fn set_force_secret(&mut self, on: bool) {
        if self.force_secret != on {
            self.force_secret = on;
            // Snapshots already written without the mark must be rewritten when they next arrive;
            // the engine's registers are sticky only if it saw SECRET, so a newly sensitive app
            // starts from a clean engine.
            if on {
                self.reset();
            }
        }
    }

    /// Take the X-6 marker: true when X-6 changed at least one entry to SECRET since the last
    /// call, so the app actor revokes derived previews built before the mark. The marker stays
    /// set while fused entries are still pending publication, so a partial publish is revoked
    /// again when the rest of the marked subtree lands.
    pub(super) fn take_x6_marked(&mut self) -> bool {
        if !self.x6_marked {
            return false;
        }
        if self.ivm.pending() == 0 {
            self.x6_marked = false;
        }
        true
    }

    /// The application announced itself as the verified Shell: broaden X-6 prompt recognition
    /// to its real dialog/window shapes (no `modal` state) and re-check nodes already fused.
    pub(super) fn set_shell_prompt(&mut self, on: bool) {
        if self.shell_prompt != on {
            self.shell_prompt = on;
            self.prompt_recheck = true;
        }
    }

    /// The application root key from `AppInfo.root`. A node with no `PARENT`-carrying snapshot
    /// is opaque to third parties unless it is this known root (M2-2 fail closed).
    pub(super) fn set_app_root(&mut self, root: Option<NodeKey>) {
        if self.app_root == root {
            return;
        }
        self.app_root = root;
        // If the root already fused, its own and its descendants' opacity may change now.
        if let Some(key) = root
            && let Some(&idx) = self.index.get(&key)
        {
            self.refresh_opaque_subtree(idx);
        }
    }

    /// Enable plugins for this application: `scope` is the identity they match on.
    pub(super) fn set_plugins(&mut self, service: Arc<dyn PluginService>, scope: ScopeSpec) {
        // A re-announced identity replaces the open scope: its facts and computed patches leave
        // before the new set derives over the same engine.
        self.release_open_plugins(true);
        let mut scope = scope;
        scope.has_terminal |= self.terminal_seen;
        self.plugins = Some(AppPlugins {
            service,
            scope,
            open: None,
        });
        self.reopen_plugins();
    }

    /// Drop the open plugin sources; when `clear_computed` is set, S1 patches leave the current
    /// engine too (the caller is about to reuse it). Runtime facts are released by the queued
    /// `Released` events on the next pump.
    fn release_open_plugins(&mut self, clear_computed: bool) {
        let Some((bridge, mut sources)) = self.plugins.as_mut().and_then(|p| p.open.take()) else {
            return;
        };
        if clear_computed {
            for m in bridge.metas() {
                self.ivm.clear_computed_source(&m.name);
            }
        }
        drop(bridge);
        sources.release();
    }

    /// (Re)open the plugin scope over the current engine; nodes are re-fed as their snapshots
    /// arrive. Each plugin gets an ADR-0024 source from its runtime grant.
    fn reopen_plugins(&mut self) {
        let opaque: crate::plugin_port::FastSet<u32> =
            self.opaque_nodes.iter().map(|n| n.0).collect();
        let Some(pl) = self.plugins.as_mut() else {
            return;
        };
        if pl.open.is_some() {
            return;
        }
        if pl.service.wants_url() && pl.scope.url.is_none() {
            // Manifests with URL globs match documents (the document actor's scope), not apps.
        }
        pl.scope.has_terminal |= self.terminal_seen;
        let Some(runner) = pl.service.open(&pl.scope, Arc::new(|| {})) else {
            return;
        };
        let metas = runner.plugins().to_vec();
        let specs = runner.fact_sources(self.facts.engine.grant_policy());
        let scope = self.facts.scope;
        let engine = self.facts.engine.clone();
        let mut bridge = PluginBridge::new(runner, pl.service.governor(), pl.scope.clone());
        bridge.set_opaque(opaque);
        let sources = PluginSources::register(&engine, scope, &metas, specs);
        pl.open = Some((bridge, sources));
    }

    /// Is `idx` opaque to third parties? True for a document boundary itself, for any
    /// descendant whose snapshot ancestry reaches a boundary, and — fail closed — for a node
    /// whose snapshot ancestry is not resolved yet (M2-2): a snapshot without `PropMask::PARENT`
    /// says nothing about the parent, so the node stays opaque until a `PARENT`-carrying reply
    /// resolves it or it is the known application root. The chain is walked through snapshot
    /// parent keys, so it is known even when an intermediate parent has not fused; a cycle or a
    /// chain deeper than the model limit is opaque.
    fn node_third_opaque(&self, idx: NodeIdx) -> bool {
        if self.document_boundaries.contains(&idx) {
            return true;
        }
        let Some(node) = self.nodes.get(idx.0 as usize).and_then(Option::as_ref) else {
            return true;
        };
        let mut node = *node;
        let max_hops =
            usize::try_from(gorca_doc_source_api::limits::MAX_DEPTH).unwrap_or(usize::MAX);
        for _ in 0..max_hops {
            if !node.parent_known {
                // No PARENT-carrying snapshot resolved this node: fail closed unless it is the
                // announced application root.
                return self.app_root != Some(node.key);
            }
            let Some(pk) = node.snap_parent else {
                // Parent read and absent: the node is a top of its own tree.
                return false;
            };
            let Some(&pi) = self.index.get(&pk) else {
                return true;
            };
            if self.document_boundaries.contains(&pi) {
                return true;
            }
            let Some(Some(pnode)) = self.nodes.get(pi.0 as usize) else {
                return true;
            };
            node = *pnode;
        }
        true
    }

    /// Record the opacity of `idx`, keeping the bridge delta sets in step.
    fn set_opaque_flag(&mut self, idx: NodeIdx, opaque: bool) {
        if opaque {
            if self.opaque_nodes.insert(idx) {
                self.opaque_removed.remove(&idx.0);
                self.opaque_added.insert(idx.0);
            }
        } else if self.opaque_nodes.remove(&idx) {
            self.opaque_added.remove(&idx.0);
            self.opaque_removed.insert(idx.0);
        }
    }

    /// Recompute opacity for `root` and its fused subtree (M2-2). Called when a node appears,
    /// changes parent or role, or its own opacity changes; a steady-state reply of a node whose
    /// status and parent are unchanged costs one chain walk instead.
    fn refresh_opaque_subtree(&mut self, root: NodeIdx) {
        let mut stack = vec![root];
        let mut seen = 0usize;
        while let Some(n) = stack.pop() {
            let opaque = self.node_third_opaque(n);
            self.set_opaque_flag(n, opaque);
            seen += 1;
            if seen >= MAX_NODES {
                continue;
            }
            if self.ivm.children(n).is_empty() {
                continue;
            }
            stack.extend_from_slice(self.ivm.children(n));
        }
    }

    /// Hand the pending opaque-set deltas to the bridge (like the document actor's frames).
    fn sync_opaque(&mut self) {
        let Some((bridge, _)) = self.plugins.as_mut().and_then(|p| p.open.as_mut()) else {
            // No open bridge: reopening passes the full set.
            self.opaque_added.clear();
            self.opaque_removed.clear();
            return;
        };
        if self.opaque_added.is_empty() && self.opaque_removed.is_empty() {
            return;
        }
        let added: Vec<u32> = self.opaque_added.drain().collect();
        let removed: Vec<u32> = self.opaque_removed.drain().collect();
        bridge.set_opaque_delta(&added, &removed);
    }

    /// True once a terminal node appeared in this application (AP-3; sticky).
    pub(super) fn has_terminal(&self) -> bool {
        self.terminal_seen
    }

    fn bridge(&mut self) -> Option<&mut PluginBridge> {
        self.plugins
            .as_mut()
            .and_then(|p| p.open.as_mut())
            .map(|(b, _)| b)
    }

    fn apply_plugin_ops(&mut self) {
        let idx = AppNodeIndex {
            index: &self.index,
            nodes: &self.nodes,
            sensitive: self.force_secret,
        };
        let Some((bridge, sources)) = self.plugins.as_mut().and_then(|p| p.open.as_mut()) else {
            return;
        };
        let ops = bridge.take_ops();
        if !ops.is_empty() {
            sources.apply(&mut self.ivm, &idx, ops);
        }
    }

    /// Apply queued runtime events, retry parked facts, run one bounded admission slice and
    /// apply the resulting events. Returns nodes published by epoch/release changes.
    fn pump_facts(&mut self) -> Vec<NodeIdx> {
        let engine = self.facts.engine.clone();
        let scope = self.facts.scope;
        let writer = self.fact_writer;
        let now = engine.now_ms();
        let mut published = Vec::new();
        let events = engine.take_events(writer);
        if !events.is_empty() {
            let idx = AppNodeIndex {
                index: &self.index,
                nodes: &self.nodes,
                sensitive: self.force_secret,
            };
            published.extend(engine.apply_events(&mut self.ivm, &events, &idx, now));
        }
        {
            let idx = AppNodeIndex {
                index: &self.index,
                nodes: &self.nodes,
                sensitive: self.force_secret,
            };
            let lookup = WriterLookup::new(&self.ivm, &idx, scope);
            engine.retry_parked(writer, &lookup);
            let _ = engine.pump(writer, &lookup, SliceBudget::default());
        }
        let events = engine.take_events(writer);
        if !events.is_empty() {
            let idx = AppNodeIndex {
                index: &self.index,
                nodes: &self.nodes,
                sensitive: self.force_secret,
            };
            published.extend(engine.apply_events(&mut self.ivm, &events, &idx, now));
        }
        published
    }

    fn fact_pending(&self) -> bool {
        self.facts.engine.pending(self.fact_writer)
            || self.facts.engine.has_events(self.fact_writer)
    }

    pub(super) fn stats(&self) -> &Arc<FuseStats> {
        &self.stats
    }

    /// The application announced itself with its profile tables: rebuild the engine for them.
    /// What was queued stays queued (it is written into the new engine); nodes known to the old
    /// one are re-added when their next snapshot arrives.
    pub(super) fn set_tables(&mut self, tables: Option<SemTables>) {
        if tables == self.tables && !self.index.is_empty() {
            return;
        }
        self.tables = tables;
        self.reset();
    }

    fn reset(&mut self) {
        // Old plugin sources leave the runtime and the old mailbox is discarded: queued events
        // carry node indices of the engine that is being replaced.
        self.release_open_plugins(false);
        let _ = self.facts.engine.take_events(self.fact_writer);
        self.ivm = build_ivm(self.tables);
        let _ = self
            .facts
            .engine
            .restore_writer(&mut self.ivm, self.fact_writer);
        self.index.clear();
        self.nodes.clear();
        self.reg_bytes.clear();
        self.orphans.clear();
        self.orphan_count = 0;
        self.pending_inval.clear();
        self.inval_sweep = None;
        self.engine_bytes = 0;
        self.awaiting_bytes = 0;
        self.free.clear();
        self.awaiting.clear();
        self.document_boundaries.clear();
        self.opaque_nodes.clear();
        self.opaque_added.clear();
        self.opaque_removed.clear();
        self.row_attrs.clear();
        self.password_nodes.clear();
        self.modal_dialogs.clear();
        self.modal_roots.clear();
        self.prompt_dialogs.clear();
        self.prompt_windows.clear();
        self.private_dirty = !self.private_windows.is_empty();
        self.private_dirty_roots.clear();
        self.focus_dirty = self.focus.is_some();
        // Reopen after the old indices are gone: the bridge gets the new (empty) opaque set,
        // never stale indices of the engine that was replaced (SF-6).
        self.reopen_plugins();
    }

    /// Queue the snapshots of a reply or push that carry a source record. `seq_of` gives the
    /// write sequence of each: the request's `issued_at` for a reply (so that a late reply never
    /// overwrites a newer observation, like the mirror's own rule), the mirror's current sequence
    /// for a push.
    pub(super) fn enqueue<'a>(
        &mut self,
        snaps: impl IntoIterator<Item = &'a Arc<NodeSnapshot>>,
        seq: u64,
    ) {
        for s in snaps {
            if s.sem().rec.is_none() {
                continue;
            }
            let bytes = usize::try_from(gorca_mirror::node_bytes(s)).unwrap_or(usize::MAX);
            while !self.queue.is_empty()
                && (self.queue.len() >= QUEUE_CAP || self.queue_bytes + bytes > QUEUE_BYTES)
            {
                self.pop_queue();
                bump(&self.stats.dropped, 1);
            }
            self.queue_bytes += bytes;
            self.queue.push_back(Queued {
                bytes,
                snap: Arc::clone(s),
                seq,
            });
            bump(&self.stats.queued, 1);
        }
    }

    fn pop_queue(&mut self) -> Option<Queued> {
        let q = self.queue.pop_front()?;
        self.queue_bytes = self.queue_bytes.saturating_sub(q.bytes);
        Some(q)
    }

    fn pop_awaiting(&mut self) -> Option<Awaiting> {
        let a = self.awaiting.pop_front()?;
        self.awaiting_bytes = self.awaiting_bytes.saturating_sub(a.bytes);
        Some(a)
    }

    fn push_awaiting(&mut self, a: Awaiting) {
        self.awaiting_bytes += a.bytes;
        self.awaiting.push_back(a);
    }

    /// The node is gone (a tombstone, a `Gone` reply): its subtree leaves the engine.
    pub(super) fn forget(&mut self, key: NodeKey) {
        let Some(&idx) = self.index.get(&key) else {
            return;
        };
        let Ok(pubs) = self.ivm.remove_subtree(idx) else {
            return;
        };
        for p in pubs {
            if let Some(b) = self.bridge() {
                b.remove(p.node.0);
            }
            self.release(p.node);
        }
    }

    fn release(&mut self, idx: NodeIdx) {
        self.document_boundaries.remove(&idx);
        self.set_opaque_flag(idx, false);
        if let Some(slot) = self.row_attrs.get_mut(idx.0 as usize) {
            *slot = None;
        }
        self.password_nodes.remove(&idx);
        self.modal_dialogs.remove(&idx);
        self.modal_roots.remove(&idx);
        self.prompt_dialogs.remove(&idx);
        self.prompt_windows.remove(&idx);
        let i = idx.0 as usize;
        if let Some(slot) = self.nodes.get_mut(i)
            && let Some(node) = slot.take()
        {
            self.index.remove(&node.key);
            self.private_dirty_roots.retain(|&r| r != idx);
            self.free.push(idx.0);
            if let Some(b) = self.reg_bytes.get_mut(i) {
                self.engine_bytes = self.engine_bytes.saturating_sub(*b as usize);
                *b = 0;
            }
        }
    }

    /// The focused node of this app changed (or was cleared).
    pub(super) fn set_focus(&mut self, focus: Option<NodeKey>) {
        if self.focus != focus {
            self.focus = focus;
            self.focus_dirty = true;
        }
    }

    /// A property event marked `mask` fields of `key` untrustworthy at mirror sequence `seq`
    /// (W-6): the registers older than it read stale, the entry the mirror carries is refreshed,
    /// and the preserved row attributes the event names are dropped (R3-S1: a `LIGHT` reply
    /// after an `ATTRS`/`AccessibleId` change must not restore the stale class or dom_id).
    pub(super) fn invalidate(&mut self, key: NodeKey, seq: u64, mask: PropMask) {
        let Some(&idx) = self.index.get(&key) else {
            return;
        };
        self.clear_row_attrs(idx, seq, mask);
        if self.pending_inval.len() >= INVAL_CAP && !self.pending_inval.contains_key(&key) {
            // Drop an arbitrary waiting entry: they are all equally old to within a pump.
            if let Some(k) = self.pending_inval.keys().next().copied() {
                self.pending_inval.remove(&k);
            }
            bump(&self.stats.inval_dropped, 1);
        }
        let e = self
            .pending_inval
            .entry(key)
            .or_insert((seq, PropMask::empty()));
        e.0 = e.0.max(seq);
        e.1 |= mask;
    }

    /// Every node of the application is untrustworthy at `seq` (flood resync, dirty-all): all
    /// preserved row attributes are dropped too (R3-S1).
    pub(super) fn invalidate_all(&mut self, seq: u64) {
        for slot in &mut self.row_attrs {
            if let Some(a) = slot
                && a.seq < seq
            {
                *slot = None;
            }
        }
        let nodes: Vec<NodeIdx> = self
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| n.as_ref().and_then(|_| u32::try_from(i).ok().map(NodeIdx)))
            .collect();
        self.pending_inval.clear();
        self.inval_sweep = Some((seq, nodes));
    }

    /// Drop the preserved row attribute fields an invalidation at `seq` names.
    fn clear_row_attrs(&mut self, idx: NodeIdx, seq: u64, mask: PropMask) {
        let Some(Some(a)) = self.row_attrs.get_mut(idx.0 as usize) else {
            return;
        };
        if a.seq >= seq {
            return;
        }
        if mask.contains(PropMask::ATTRS) {
            a.tag = None;
            a.class = None;
            a.aria_role = None;
        }
        if mask.intersects(PropMask::ATTRS | PropMask::ACCESSIBLE_ID) {
            a.dom_id = None;
        }
        a.seq = seq;
    }

    /// Write the waiting invalidations into the engine (a bounded part of a sweep per step).
    fn apply_invalidations(&mut self, inputs: &mut Vec<Input>) {
        let pending: Vec<(NodeKey, (u64, PropMask))> = self.pending_inval.drain().collect();
        for (key, (seq, mask)) in pending {
            if let Some(&node) = self.index.get(&key) {
                self.clear_row_attrs(node, seq, mask);
                if mask.intersects(super::FUSED_FIELDS) {
                    inputs.push(Input::Inval {
                        node,
                        src: PrimarySlot::P0,
                        seq,
                    });
                }
            }
        }
        if let Some((seq, mut nodes)) = self.inval_sweep.take() {
            let take = nodes.len().min(INVAL_SWEEP_CHUNK);
            let start = nodes.len() - take;
            for node in nodes.drain(start..) {
                self.clear_row_attrs(node, seq, PropMask::ALL);
                inputs.push(Input::Inval {
                    node,
                    src: PrimarySlot::P0,
                    seq,
                });
            }
            if !nodes.is_empty() {
                self.inval_sweep = Some((seq, nodes));
            }
        }
    }

    /// True while queued or dirty work is left: the actor asks to be woken again.
    pub(super) fn has_work(&self) -> bool {
        !self.queue.is_empty()
            || !self.awaiting.is_empty()
            || self.ivm.pending() > 0
            || self
                .plugins
                .as_ref()
                .and_then(|p| p.open.as_ref())
                .is_some_and(|(b, _)| b.has_work())
            || !self.pending_inval.is_empty()
            || self.inval_sweep.is_some()
            || self.prompt_recheck
            || self.private_dirty
            || !self.private_dirty_roots.is_empty()
            || self.fact_pending()
    }

    pub(super) fn work_left(&self) -> usize {
        self.queue.len()
            + self.awaiting.len()
            + self.ivm.pending()
            + self.pending_inval.len()
            + self.inval_sweep.as_ref().map_or(0, |(_, n)| n.len())
            + usize::from(self.prompt_recheck)
            + usize::from(self.private_dirty)
            + self.private_dirty_roots.len()
            + usize::from(self.fact_pending())
    }

    /// Bytes the writer holds: queued snapshots, waiting records, engine registers.
    #[cfg(test)]
    pub(super) fn held_bytes(&self) -> (usize, usize, usize) {
        (self.queue_bytes, self.awaiting_bytes, self.engine_bytes)
    }

    pub(super) fn node_count(&self) -> usize {
        self.index.len()
    }

    /// The fused entry of `key` as a reader must see it (`Ivm::entry_view`).
    pub(super) fn entry_of(&self, key: NodeKey) -> Option<Arc<SemEntry>> {
        self.ivm.entry_view(*self.index.get(&key)?)
    }

    /// The S0 row last handed to the bridge for `key` (test observation).
    #[cfg(test)]
    pub(super) fn plugin_row_of(&self, key: NodeKey) -> Option<crate::plugin_port::Row> {
        let &idx = self.index.get(&key)?;
        let (bridge, _) = self.plugins.as_ref()?.open.as_ref()?;
        bridge.row(idx.0).cloned()
    }

    fn alloc(
        &mut self,
        key: NodeKey,
        parent: Option<NodeIdx>,
        snap_parent: Option<NodeKey>,
        parent_known: bool,
    ) -> Option<NodeIdx> {
        if let Some(&i) = self.index.get(&key) {
            // Re-fused node: keep the snapshot parent current for the X-10 ancestry walk.
            if let Some(node) = self.nodes.get_mut(i.0 as usize).and_then(Option::as_mut) {
                node.snap_parent = snap_parent;
                node.parent_known = parent_known;
            }
            return Some(i);
        }
        let n = match self.free.pop() {
            Some(n) => n,
            None => u32::try_from(self.nodes.len()).ok()?,
        };
        let idx = NodeIdx(n);
        self.ivm.add_node(idx, parent).ok()?;
        let slot = n as usize;
        if self.nodes.len() <= slot {
            self.nodes.resize(slot + 1, None);
        }
        self.nodes[slot] = Some(FusedNode {
            key,
            parent,
            snap_parent,
            parent_known,
        });
        self.index.insert(key, idx);
        self.adopt_orphans(key, idx);
        Some(idx)
    }

    /// `child` is `parent`'s child (the engine learned it after the child existed): link it and
    /// keep the focus-chain bookkeeping in step. A refused move (a cycle in a hostile tree) leaves
    /// the node where it was.
    fn link(&mut self, child: NodeIdx, parent: NodeIdx) {
        if self.ivm.parent(child) == Some(parent) {
            return;
        }
        if self.ivm.reparent(child, Some(parent)).is_ok()
            && let Some(Some(node)) = self.nodes.get_mut(child.0 as usize)
        {
            node.parent = Some(parent);
            if let Some(b) = self.bridge() {
                b.touch(parent.0);
            }
        }
    }

    fn adopt_orphans(&mut self, key: NodeKey, idx: NodeIdx) {
        let Some(kids) = self.orphans.remove(&key) else {
            return;
        };
        self.orphan_count = self.orphan_count.saturating_sub(kids.len());
        for k in kids {
            if let Some(&ci) = self.index.get(&k)
                && self.ivm.parent(ci).is_none()
            {
                self.link(ci, idx);
            }
        }
    }

    fn remember_orphan(&mut self, parent: NodeKey, child: NodeKey) {
        if self.orphan_count >= ORPHAN_CAP {
            self.orphans.clear();
            self.orphan_count = 0;
        }
        let list = self.orphans.entry(parent).or_default();
        if !list.contains(&child) {
            list.push(child);
            self.orphan_count += 1;
        }
    }

    /// Write one queued snapshot into the registers.
    fn apply_one(&mut self, q: &Queued, inputs: &mut Vec<Input>) {
        let Some(rec0) = q.snap.sem().rec.clone() else {
            return;
        };
        let key = q.snap.key();
        let existing = self.index.get(&key).copied();
        let old_node = existing.and_then(|i| {
            self.nodes
                .get(i.0 as usize)
                .and_then(Option::as_ref)
                .copied()
        });
        let old_parent = old_node.and_then(|n| n.snap_parent);
        let old_known = old_node.map(|n| n.parent_known);
        // A reply without `PropMask::PARENT` (a focus/LIGHT fetch that did not ask for the
        // parent, M2-2/R3-M1) says nothing about the ancestry: keep the known snapshot parent
        // instead of overwriting it with `None`. A brand-new node stays unresolved (opaque to
        // third parties) unless it is the announced application root.
        let have_parent = q.snap.have().contains(PropMask::PARENT);
        let (snap_parent, parent_known) = if have_parent {
            (q.snap.parent(), true)
        } else if let Some(old) = old_node {
            (old.snap_parent, old.parent_known)
        } else if self.app_root == Some(key) {
            (None, true)
        } else {
            (None, false)
        };
        let parent = snap_parent.and_then(|p| self.index.get(&p).copied());
        let old_boundary = existing.is_some_and(|i| self.document_boundaries.contains(&i));
        let old_opaque = existing.is_some_and(|i| self.opaque_nodes.contains(&i));
        let private_node = self.in_private_window(key, snap_parent);
        let rec = if (self.force_secret || private_node)
            && !rec0.sem.flags.contains(gorca_model::sem::SemFlags::SECRET)
        {
            Arc::new(gorca_model::with_secret_record(&rec0))
        } else {
            Arc::clone(&rec0)
        };
        let Some(idx) = self.alloc(key, parent, snap_parent, parent_known) else {
            return;
        };
        self.last_seq = self.last_seq.max(q.seq);
        let role = rec.sem.role;
        let flags = rec.sem.flags;
        let boundary = is_document_boundary_role(role);
        if boundary {
            self.document_boundaries.insert(idx);
        } else {
            self.document_boundaries.remove(&idx);
        }
        if role == SemRole::Terminal {
            self.terminal_seen = true;
            if let Some(pl) = &mut self.plugins {
                pl.scope.has_terminal = true;
            }
        }
        let is_password =
            role == gorca_model::sem::SemRole::PasswordBox || q.snap.native_password();
        if is_password {
            self.password_nodes.insert(idx);
        } else {
            self.password_nodes.remove(&idx);
        }
        let is_dialog = matches!(
            role,
            gorca_model::sem::SemRole::Dialog | gorca_model::sem::SemRole::AlertDialog
        );
        let is_modal = is_dialog && flags.contains(gorca_model::sem::SemFlags::MODAL);
        if is_dialog {
            self.prompt_dialogs.insert(idx);
            if is_modal {
                self.modal_dialogs.insert(idx);
            } else {
                self.modal_dialogs.remove(&idx);
                self.modal_roots.remove(&idx);
            }
        } else {
            self.prompt_dialogs.remove(&idx);
            self.modal_dialogs.remove(&idx);
            self.modal_roots.remove(&idx);
        }
        if role == gorca_model::sem::SemRole::Window {
            self.prompt_windows.insert(idx);
        } else {
            self.prompt_windows.remove(&idx);
        }
        match (snap_parent, parent) {
            // The parent is known now but was not when the node was first added.
            (Some(_), Some(p)) => self.link(idx, p),
            (Some(pk), None) if have_parent || old_node.is_some() => {
                self.remember_orphan(pk, key);
            }
            (Some(_), None) | (None, _) => {}
        }
        // Third-party opacity (M2-1, M2-2): document boundaries are Document/DocumentWeb/Iframe
        // and a node is opaque until its snapshot ancestry is known to be outside them. A new
        // node, a changed parent or boundary status, or a change of the node's own opacity
        // re-walks the subtree; a steady-state reply costs one chain walk.
        let node_opaque = self.node_third_opaque(idx);
        let structural = existing.is_none()
            || old_parent != snap_parent
            || old_known != Some(parent_known)
            || old_boundary != boundary
            || old_opaque != node_opaque;
        if structural {
            self.refresh_opaque_subtree(idx);
        } else {
            self.set_opaque_flag(idx, node_opaque);
        }
        // The S0 row, keeping the attribute-derived fields of the previous row when this reply
        // omitted ATTRS (a LIGHT prefetch refresh) or the AccessibleId property (M3-3).
        let mut row = row_of(&q.snap, &rec);
        let have = q.snap.have();
        if let Some(prev) = self
            .row_attrs
            .get(idx.0 as usize)
            .and_then(Option::as_ref)
            .cloned()
        {
            if !have.contains(PropMask::ATTRS) {
                if row.tag.is_none() {
                    row.tag = prev.tag;
                }
                if row.class.is_none() {
                    row.class = prev.class;
                }
                if row.aria_role.is_none() {
                    row.aria_role = prev.aria_role;
                }
            }
            // A reply that read `AccessibleId` (even empty) is authoritative for `dom_id`; one
            // that timed out or met an unsupported property keeps the previous id (R3-S1).
            if !have.contains(PropMask::ACCESSIBLE_ID) && row.dom_id.is_none() {
                row.dom_id = prev.dom_id;
            }
        }
        if self.row_attrs.len() <= idx.0 as usize {
            self.row_attrs.resize(idx.0 as usize + 1, None);
        }
        self.row_attrs[idx.0 as usize] = Some(RowAttrs {
            tag: row.tag.clone(),
            class: row.class.clone(),
            aria_role: row.aria_role.clone(),
            dom_id: row.dom_id.clone(),
            seq: q.seq,
        });
        self.sync_opaque();
        if let Some(b) = self.bridge() {
            b.upsert(idx.0, row);
        }
        // Existing children whose snapshots arrived before this ancestor became private still
        // need the subtree mark. Nodes that arrive under an already-private ancestor are marked
        // here directly, so a streaming private page does not re-scan its whole subtree per step.
        // A private window frame that fuses late always re-walks its existing subtree, even when
        // its direct children are already secret (a deeper descendant may still be unmarked).
        if private_node && !self.ivm.children(idx).is_empty() {
            let is_root = self.private_windows.contains(&key);
            let has_visible_child = self.ivm.children(idx).iter().any(|&c| {
                self.ivm
                    .entry_or_provisional(c)
                    .is_none_or(|e| !e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET))
            });
            if (is_root || has_visible_child) && !self.private_dirty_roots.contains(&idx) {
                self.private_dirty_roots.push(idx);
            }
        }
        inputs.push(Input::Life {
            node: idx,
            src: PrimarySlot::P0,
            seq: q.seq,
            alive: true,
        });
        for w in writes_of(&rec) {
            inputs.push(Input::Obs {
                node: idx,
                src: PrimarySlot::P0,
                seq: q.seq,
                write: w,
            });
        }
        // Every text register counts (the rare ones too), so a hostile page cannot hide bytes
        // in a field the bound does not see.
        let strings = rec.name.as_deref().map_or(0, str::len)
            + rec.sem.text.as_deref().map_or(0, SemText::heap_bytes);
        let regs = NODE_FIXED + strings;
        if self.reg_bytes.len() <= idx.0 as usize {
            self.reg_bytes.resize(idx.0 as usize + 1, 0);
        }
        let old = std::mem::replace(
            &mut self.reg_bytes[idx.0 as usize],
            u32::try_from(regs).unwrap_or(u32::MAX),
        ) as usize;
        self.engine_bytes = (self.engine_bytes + regs).saturating_sub(old);
        let bytes = std::mem::size_of::<SrcRecord>()
            + rec.name.as_deref().map_or(0, str::len)
            + rec.sem.text.as_deref().map_or(0, SemText::heap_bytes);
        while !self.awaiting.is_empty()
            && (self.awaiting.len() >= AWAITING_CAP || self.awaiting_bytes + bytes > AWAITING_BYTES)
        {
            self.pop_awaiting();
        }
        // The mirror matches its own snapshot's record by pointer: keep that record for the
        // attach, even when the engine was fed a secret-marked copy (X-5).
        self.push_awaiting(Awaiting {
            bytes,
            key,
            idx,
            rec: rec0,
        });
        bump(&self.stats.applied, 1);
    }

    /// Does `idx` (a Window) have another Window above it? The Shell's lock/unlock prompt is a
    /// nested window over "Main stage"; the outermost Shell window is never a prompt root, so a
    /// password anywhere in the Shell UI cannot exclude the whole Shell subtree.
    fn has_window_ancestor(&self, idx: NodeIdx) -> bool {
        let max_hops =
            usize::try_from(gorca_doc_source_api::limits::MAX_DEPTH).unwrap_or(usize::MAX);
        let mut cur = self.ivm.parent(idx);
        for _ in 0..max_hops {
            let Some(p) = cur else { break };
            if self.prompt_windows.contains(&p) {
                return true;
            }
            cur = self.ivm.parent(p);
        }
        false
    }

    /// ADR-0002 X-10: mark a browser private/incognito window frame subtree secret (sticky).
    pub(super) fn mark_private_window(&mut self, window: NodeKey) {
        if self.private_windows.insert(window) {
            self.private_dirty = true;
        }
    }

    /// Is `key` the private window frame itself or inside one? Walks the stored snapshot-parent
    /// keys through fused nodes, so ancestry is known even when an intermediate parent has not
    /// fused yet (an unfused ancestor simply ends the walk; the descendant is re-marked when the
    /// ancestor fuses). Bounded by the engine's maximum depth.
    fn in_private_window(&self, key: NodeKey, snap_parent: Option<NodeKey>) -> bool {
        if self.private_windows.is_empty() {
            return false;
        }
        if self.private_windows.contains(&key) {
            return true;
        }
        let max_hops =
            usize::try_from(gorca_doc_source_api::limits::MAX_DEPTH).unwrap_or(usize::MAX);
        let mut cur = snap_parent;
        for _ in 0..max_hops {
            let Some(k) = cur else { break };
            if self.private_windows.contains(&k) {
                return true;
            }
            let Some(&idx) = self.index.get(&k) else {
                break;
            };
            let Some(node) = self.nodes.get(idx.0 as usize).and_then(Option::as_ref) else {
                break;
            };
            cur = node.snap_parent;
        }
        false
    }

    /// X-10: mark every node of every private window frame subtree SECRET in the engine and mask
    /// plugin rows before the plugins run in this step. Future snapshots are marked in
    /// [`Self::apply_one`] by their stored snapshot ancestry; this catches existing nodes, late
    /// marks whose frame is not fused, and subtrees whose children preceded their private
    /// ancestor.
    fn enforce_private(&mut self) {
        if !self.private_dirty && self.private_dirty_roots.is_empty() {
            return;
        }
        let full = std::mem::take(&mut self.private_dirty);
        let dirty_roots = std::mem::take(&mut self.private_dirty_roots);
        if self.force_secret || self.private_windows.is_empty() {
            return;
        }
        let mut seeds: Vec<NodeIdx> = Vec::new();
        if full {
            for root_key in &self.private_windows {
                if let Some(&root) = self.index.get(root_key)
                    && self.ivm.contains(root)
                {
                    seeds.push(root);
                }
            }
            // The private frame may never fuse (only the doc hint identified it): any fused node
            // whose stored snapshot ancestry reaches a private root is still part of the
            // subtree, even when its engine link was dropped or it is not under a fused root.
            for i in 0..self.nodes.len() {
                let Some(node) = self.nodes[i].as_ref() else {
                    continue;
                };
                if self.in_private_window(node.key, node.snap_parent)
                    && let Ok(idx) = u32::try_from(i)
                {
                    seeds.push(NodeIdx(idx));
                }
            }
        }
        seeds.extend(dirty_roots);
        let mut inputs: Vec<Input> = Vec::new();
        let mut seen: HashSet<NodeIdx> = HashSet::new();
        for seed in seeds {
            if !self.ivm.contains(seed) {
                continue;
            }
            let mut stack = vec![seed];
            while let Some(n) = stack.pop() {
                if !seen.insert(n) || !self.ivm.contains(n) {
                    continue;
                }
                stack.extend_from_slice(self.ivm.children(n));
                if let Some(e) = self.ivm.entry_or_provisional(n) {
                    if !e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET) {
                        inputs.push(Input::Obs {
                            node: n,
                            src: PrimarySlot::P0,
                            seq: self.last_seq,
                            write: Write::Val(Val::Flags(
                                e.sem.flags | gorca_model::sem::SemFlags::SECRET,
                            )),
                        });
                    }
                } else {
                    inputs.push(Input::Obs {
                        node: n,
                        src: PrimarySlot::P0,
                        seq: self.last_seq,
                        write: Write::Val(Val::Flags(gorca_model::sem::SemFlags::SECRET)),
                    });
                }
            }
        }
        if !inputs.is_empty() {
            let rep = self.ivm.apply(inputs);
            for e in rep.errors {
                tracing::debug!(error = %e, "fuse X-10 input refused");
            }
        }
        for n in seen {
            if let Some(b) = self.bridge() {
                b.mask_secret(n.0);
            }
        }
    }

    /// X-6: mark the subtree of every prompt root containing a password node secret. A root is a
    /// modal Dialog/AlertDialog in any application, or, in the verified Shell, any Dialog/
    /// AlertDialog or nested Window (real GNOME Shell polkit and lock prompts carry no `modal`
    /// state). Writes the flag into the registers; the fused entries refresh into the mirror.
    fn enforce_x6(&mut self) {
        if self.force_secret || self.password_nodes.is_empty() {
            return;
        }
        let passwords: Vec<NodeIdx> = self.password_nodes.iter().copied().collect();
        for p in passwords {
            if !self.ivm.contains(p) {
                self.password_nodes.remove(&p);
                continue;
            }
            let mut cur = self.ivm.parent(p);
            let mut hops = 0usize;
            let max_hops =
                usize::try_from(gorca_doc_source_api::limits::MAX_DEPTH).unwrap_or(usize::MAX);
            while let Some(a) = cur {
                hops += 1;
                if hops > max_hops {
                    break;
                }
                let root = self.modal_dialogs.contains(&a)
                    || (self.shell_prompt
                        && (self.prompt_dialogs.contains(&a)
                            || (self.prompt_windows.contains(&a) && self.has_window_ancestor(a))));
                if root {
                    self.modal_roots.insert(a);
                    break;
                }
                cur = self.ivm.parent(a);
            }
        }
        let roots: Vec<NodeIdx> = self.modal_roots.iter().copied().collect();
        let mut inputs: Vec<Input> = Vec::new();
        let mut seen: HashSet<NodeIdx> = HashSet::new();
        for root in roots {
            if !self.ivm.contains(root) {
                continue;
            }
            let mut stack = vec![root];
            while let Some(n) = stack.pop() {
                if !seen.insert(n) || !self.ivm.contains(n) {
                    continue;
                }
                stack.extend_from_slice(self.ivm.children(n));
                if let Some(e) = self.ivm.entry_or_provisional(n)
                    && !e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET)
                {
                    inputs.push(Input::Obs {
                        node: n,
                        src: PrimarySlot::P0,
                        seq: self.last_seq,
                        write: Write::Val(Val::Flags(
                            e.sem.flags | gorca_model::sem::SemFlags::SECRET,
                        )),
                    });
                }
            }
        }
        if !inputs.is_empty() {
            self.x6_marked = true;
            let rep = self.ivm.apply(inputs);
            for e in rep.errors {
                tracing::debug!(error = %e, "fuse X-6 input refused");
            }
        }
        // A plugin row sent when the node was first added may still carry text from before the
        // password made the dialog secret; mask it before the plugins run in this step.
        for n in seen {
            if let Some(b) = self.bridge() {
                b.mask_secret(n.0);
            }
        }
    }

    fn refresh_focus_chain(&mut self) -> Vec<NodeIdx> {
        self.focus_dirty = false;
        let mut chain = Vec::new();
        let mut cur = self.focus.and_then(|k| self.index.get(&k).copied());
        while let Some(i) = cur {
            if chain.len() >= FOCUS_CHAIN || chain.contains(&i) {
                break;
            }
            chain.push(i);
            cur = self
                .nodes
                .get(i.0 as usize)
                .and_then(Option::as_ref)
                .and_then(|n| n.parent);
        }
        self.ivm.set_focus_chain(&chain);
        chain
    }

    /// One bounded unit of work: write queued snapshots into the registers, fuse (focus chain
    /// first), attach the results to the mirror. Returns whether work is left.
    pub(super) fn step(&mut self, mirror: &mut MirrorWriter, budget: Duration) -> bool {
        if !self.has_work() && !self.focus_dirty {
            return false;
        }
        // The start of this writer turn: the plugins' bounded wait is measured from here.
        let t0 = now_ns();
        if let Some(b) = self.bridge() {
            b.begin_turn();
        }
        if self.index.len() >= MAX_NODES || self.engine_bytes >= ENGINE_BYTES {
            bump(&self.stats.resets, 1);
            self.reset();
        }
        let deadline = Instant::now() + budget;
        let mut inputs: Vec<Input> = Vec::new();
        let mut n = 0u32;
        while let Some(q) = self.pop_queue() {
            self.apply_one(&q, &mut inputs);
            n += 1;
            // The clock is read every few nodes: a node is a handful of register writes.
            if n.is_multiple_of(16) && Instant::now() >= deadline {
                break;
            }
        }
        self.apply_invalidations(&mut inputs);
        let ms = self.facts.engine.now_ms();
        inputs.push(Input::Tick(ms));
        let rep = self.ivm.apply(inputs);
        for e in rep.errors {
            tracing::debug!(error = %e, "fuse input refused");
        }
        self.enforce_x6();
        self.enforce_private();
        self.sync_opaque();
        self.prompt_recheck = false;
        let mut chain: Vec<NodeIdx> = Vec::new();
        if self.focus_dirty {
            chain = self.refresh_focus_chain();
        }
        // Plugins (M18a): the focus chain's watched nodes derive first (one bounded wait per
        // keypress path), then the dirty ones in the background; what arrived is admitted.
        if let Some((bridge, _)) = self.plugins.as_mut().and_then(|p| p.open.as_mut()) {
            let tree = IvmTree(&self.ivm);
            if !chain.is_empty() {
                let ids: Vec<u32> = chain.iter().map(|c| c.0).collect();
                bridge.interactive(&ids, &tree, t0);
            }
            bridge.background(&tree);
        }
        self.apply_plugin_ops();
        let mut published: Vec<NodeIdx> = self.pump_facts();
        // Progress is guaranteed: a spent budget still fuses a few nodes, focus chain first.
        let budget = if Instant::now() >= deadline {
            Budget::calls(FLOOR_FUSIONS)
        } else {
            Budget::until(deadline)
        };
        let run = self.ivm.run_with(budget, &mut |p| {
            if p.entry.is_some() {
                published.push(p.node);
            }
        });
        self.attach(mirror, run.pending == 0, deadline);
        self.refresh(mirror, &published);
        let more = self.has_work();
        if more {
            bump(&self.stats.carried, 1);
        }
        more
    }

    /// Re-fused entries of nodes whose snapshot already carries one: a parent whose content name
    /// followed its children, a node a property event made stale. (A snapshot still waiting for
    /// its first entry is [`Self::attach`]'s.)
    fn refresh(&mut self, mirror: &mut MirrorWriter, published: &[NodeIdx]) {
        for &idx in published {
            let Some(Some(node)) = self.nodes.get(idx.0 as usize) else {
                continue;
            };
            let key = node.key;
            let Some(entry) = self.ivm.entry_view(idx) else {
                continue;
            };
            if mirror.refresh_sem(key, entry) {
                bump(&self.stats.refreshed, 1);
            }
        }
    }

    /// Attach the entries of the nodes that are no longer dirty. With nothing pending every
    /// waiting entry is ready; otherwise only a bounded prefix is examined.
    fn attach(&mut self, mirror: &mut MirrorWriter, all: bool, deadline: Instant) {
        let mut scan = if all {
            self.awaiting.len()
        } else {
            self.awaiting.len().min(AWAITING_SCAN)
        };
        let mut done = 0u32;
        while scan > 0 {
            // Bounded like the rest of the step: after a large dump the waiting entries drain
            // over several steps, never in one multi-millisecond burst (the first 16 always go).
            if done >= 16 && done.is_multiple_of(16) && Instant::now() >= deadline {
                break;
            }
            done += 1;
            scan -= 1;
            let Some(a) = self.pop_awaiting() else {
                break;
            };
            if self.index.get(&a.key) != Some(&a.idx) {
                continue;
            }
            // PV-1: a node still waiting for its fusion gets its provisional entry now; the real
            // fusion publishes later and `refresh` replaces it.
            let Some(entry) = self.ivm.entry_or_provisional(a.idx) else {
                if self.ivm.is_dirty(a.idx) {
                    self.push_awaiting(a);
                }
                continue;
            };
            if mirror.attach_sem(a.key, &a.rec, entry) {
                bump(&self.stats.attached, 1);
            } else {
                bump(&self.stats.attach_missed, 1);
            }
        }
    }
}

/// Fuse a set of snapshots (with records) the way an app actor would and return the mirror's
/// copies, in the order given, each with its fused entry attached. For conformance tests and
/// tools: the corpus tests of the connector run the real writer on recorded pages with it.
/// Nodes the mirror refuses are returned as given.
pub fn fuse_snapshots(
    tables: Option<SemTables>,
    nodes: &[Arc<NodeSnapshot>],
) -> Vec<Arc<NodeSnapshot>> {
    use gorca_mirror::{ApplyOrigin, MirrorRead};
    let (mut mirror, read) = gorca_mirror::mirror();
    let mut w = FuseWriter::new(tables);
    for chunk in nodes.chunks(512) {
        let o = mirror.apply(
            gorca_model::SnapshotBatch::new(chunk.to_vec()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        let _ = o;
        w.enqueue(chunk, 1);
        while w.step(&mut mirror, Duration::from_millis(50)) {}
    }
    while w.step(&mut mirror, Duration::from_millis(50)) {}
    nodes
        .iter()
        .map(|n| read.get(n.key()).hit().unwrap_or_else(|| Arc::clone(n)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_port::PluginTier;
    use crate::plugin_port::testing::{svc, svc_full};
    use gorca_mirror::ApplyOrigin;
    use gorca_model::sem::{Group, SemRole};
    use gorca_model::{AppId, ConnectorId, Freshness, LocalId, Role, StateSet};

    fn key(n: u64) -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(n),
        }
    }

    fn snap(
        n: u64,
        parent: Option<u64>,
        role: SemRole,
        name: &str,
        class: Option<&str>,
    ) -> Arc<NodeSnapshot> {
        let mut rec = SrcRecord::default();
        rec.sem.role = role;
        rec.name = Some(Arc::from(name));
        rec.known.set(Group::Role, true);
        rec.known.set(Group::Name, true);
        rec.class = class.map(Arc::from);
        // A real connector reply with a parent carries `PropMask::PARENT` (M2-2 / R3-M1):
        // a reply without it says nothing about ancestry.
        Arc::new(
            NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
                .with_name(Some(Arc::from(name)))
                .with_parent(parent.map(key))
                .with_have(gorca_model::PropMask::PRESENT | gorca_model::PropMask::PARENT)
                .with_sem(gorca_model::NodeSem {
                    rec: Some(Arc::new(rec)),
                    entry: None,
                })
                .with_source(Role::Unknown, StateSet::empty()),
        )
    }

    fn run(w: &mut FuseWriter, m: &mut gorca_mirror::MirrorWriter) {
        while w.step(m, Duration::from_millis(50)) {}
    }

    fn name(w: &FuseWriter, n: u64) -> Option<String> {
        w.entry_of(key(n))
            .and_then(|e| e.name.as_deref().map(str::to_owned))
    }

    /// A snapshot with explicit attribute-derived record fields; `have_attrs` controls whether
    /// the reply carried `PropMask::ATTRS` (a LIGHT prefetch does not, M3-3).
    #[allow(clippy::too_many_arguments)]
    fn snap_attrs(
        n: u64,
        parent: Option<u64>,
        role: SemRole,
        name: &str,
        class: Option<&str>,
        dom_id: Option<&str>,
        have_attrs: bool,
    ) -> Arc<NodeSnapshot> {
        let mut rec = SrcRecord::default();
        rec.sem.role = role;
        rec.name = Some(Arc::from(name));
        rec.known.set(Group::Role, true);
        rec.known.set(Group::Name, true);
        rec.class = class.map(Arc::from);
        rec.dom_id = dom_id.map(Arc::from);
        let have = if have_attrs {
            gorca_model::PropMask::PRESENT
                | gorca_model::PropMask::ATTRS
                | gorca_model::PropMask::PARENT
        } else {
            gorca_model::PropMask::PRESENT | gorca_model::PropMask::PARENT
        };
        Arc::new(
            NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
                .with_name(Some(Arc::from(name)))
                .with_parent(parent.map(key))
                .with_have(have)
                .with_sem(gorca_model::NodeSem {
                    rec: Some(Arc::new(rec)),
                    entry: None,
                })
                .with_source(Role::Unknown, StateSet::empty()),
        )
    }

    #[test]
    fn a_plugin_patch_reaches_the_app_actors_fused_entry() {
        let (service, jobs) = svc(false);
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        w.set_plugins(
            service,
            ScopeSpec {
                app: Arc::from("somebrowser"),
                ..ScopeSpec::default()
            },
        );
        let nodes = vec![
            snap(1, None, SemRole::Generic, "root", None),
            snap(2, Some(1), SemRole::Button, "AL Alice 15:00", Some("watch")),
            snap(3, Some(2), SemRole::StaticText, "Alice", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(nodes.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&nodes, 1);
        run(&mut w, &mut mirror);
        assert_eq!(name(&w, 2).as_deref(), Some("Alice!"));
        assert_eq!(*jobs.lock().unwrap(), 1);
        // The focus lands on the watched node: it already has a live fact, so nothing is asked.
        w.set_focus(Some(key(2)));
        run(&mut w, &mut mirror);
        assert_eq!(*jobs.lock().unwrap(), 1);
        // The child the call read changes: one more call.
        let n3 = snap(3, Some(2), SemRole::StaticText, "Bob", None);
        mirror.apply(
            gorca_model::SnapshotBatch::new(vec![Arc::clone(&n3)]),
            ApplyOrigin::Reply { issued_at: 2 },
        );
        w.enqueue(&[n3], 2);
        run(&mut w, &mut mirror);
        assert_eq!(name(&w, 2).as_deref(), Some("Bob!"));
        assert_eq!(*jobs.lock().unwrap(), 2);
    }

    /// M2 / G-23 (ADR-0031 SC-5, AS-3): an application scope's embedded web documents
    /// (DocumentWeb / Iframe subtrees) are opaque to a third party: absent from its snapshots
    /// and never watched; the first party still sees them; a watched row moved under the
    /// document later loses its fact.
    #[test]
    fn a_third_party_app_plugin_never_sees_an_embedded_document_subtree() {
        for (tier, sees_inner) in [
            (PluginTier::TrustedThirdParty, false),
            (PluginTier::FirstParty, true),
        ] {
            let (service, _jobs, probe) = svc_full(false, false, tier, None);
            let (mut mirror, _read) = gorca_mirror::mirror();
            let mut w = FuseWriter::with_app(key(1).app, None);
            w.set_plugins(
                service,
                ScopeSpec {
                    app: Arc::from("somebrowser"),
                    ..ScopeSpec::default()
                },
            );
            let nodes = vec![
                snap(1, None, SemRole::Generic, "root", None),
                snap(2, Some(1), SemRole::Window, "Browser", None),
                snap(3, Some(2), SemRole::Button, "Outer", Some("watch")),
                snap(4, Some(3), SemRole::StaticText, "o", None),
                snap(5, Some(2), SemRole::DocumentWeb, "Page", None),
                snap(6, Some(5), SemRole::Button, "Inner", Some("watch")),
                snap(7, Some(6), SemRole::StaticText, "i", None),
            ];
            mirror.apply(
                gorca_model::SnapshotBatch::new(nodes.clone()),
                ApplyOrigin::Reply { issued_at: 1 },
            );
            w.enqueue(&nodes, 1);
            run(&mut w, &mut mirror);
            assert_eq!(
                name(&w, 3).as_deref(),
                Some("o!"),
                "{tier:?}: outside the document"
            );
            assert_eq!(
                name(&w, 6).as_deref(),
                Some(if sees_inner { "i!" } else { "Inner" }),
                "{tier:?}: inside the document"
            );
            let seen: Vec<u32> = probe
                .rows
                .lock()
                .unwrap()
                .iter()
                .flat_map(|(_, rows)| rows.iter().copied())
                .collect();
            if sees_inner {
                assert!(seen.contains(&5), "the first party sees the document");
            } else {
                // Node indices in insertion order: 5, 6 and 7 are the document subtree.
                assert!(
                    seen.iter().all(|n| *n < 4),
                    "snapshots carried the document subtree: {seen:?}"
                );
            }
            if !sees_inner {
                // The watched row moves under the document: its fact is retracted.
                let moved = snap(3, Some(5), SemRole::Button, "Outer", Some("watch"));
                mirror.apply(
                    gorca_model::SnapshotBatch::new(vec![Arc::clone(&moved)]),
                    ApplyOrigin::Reply { issued_at: 2 },
                );
                w.enqueue(&[moved], 2);
                run(&mut w, &mut mirror);
                assert_eq!(
                    name(&w, 3).as_deref(),
                    Some("Outer"),
                    "retracted behind the document"
                );
                assert_eq!(name(&w, 6).as_deref(), Some("Inner"));
            }
        }
    }

    /// M1 / AP-3: a terminal node in the application ends third-party work: facts are
    /// retracted, no later change schedules a job, and a scope opened afterwards carries
    /// `has_terminal` so the daemon's classifier keeps third parties off (G-28).
    #[test]
    fn a_terminal_node_ends_third_party_work_and_is_reported_in_the_scope() {
        let (service, jobs, probe) = svc_full(false, false, PluginTier::TrustedThirdParty, None);
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        w.set_plugins(
            service,
            ScopeSpec {
                app: Arc::from("terminal-app"),
                ..ScopeSpec::default()
            },
        );
        let nodes = vec![
            snap(1, None, SemRole::Generic, "root", None),
            snap(2, Some(1), SemRole::Button, "Run", Some("watch")),
            snap(3, Some(2), SemRole::StaticText, "go", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(nodes.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&nodes, 1);
        run(&mut w, &mut mirror);
        assert_eq!(name(&w, 2).as_deref(), Some("go!"));
        let before = *jobs.lock().unwrap();
        assert!(before >= 1);
        let term = vec![
            snap(4, Some(1), SemRole::Terminal, "Terminal", None),
            snap(5, Some(4), SemRole::StaticText, "prompt", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(term.clone()),
            ApplyOrigin::Reply { issued_at: 2 },
        );
        w.enqueue(&term, 2);
        run(&mut w, &mut mirror);
        assert_eq!(
            name(&w, 2).as_deref(),
            Some("Run"),
            "third-party fact retracted"
        );
        let after_terminal = *jobs.lock().unwrap();
        // A later change of the watched row schedules no job.
        let changed = snap(
            2,
            Some(1),
            SemRole::Button,
            "Run Again",
            Some("watch changed"),
        );
        mirror.apply(
            gorca_model::SnapshotBatch::new(vec![Arc::clone(&changed)]),
            ApplyOrigin::Reply { issued_at: 3 },
        );
        w.enqueue(&[changed], 3);
        run(&mut w, &mut mirror);
        assert_eq!(
            *jobs.lock().unwrap(),
            after_terminal,
            "no job after the terminal"
        );
        assert!(w.has_terminal());

        // A scope opened after the terminal row was fused knows it at open (G-28).
        let (service2, jobs2, probe2) = svc_full(false, false, PluginTier::TrustedThirdParty, None);
        let (mut m2, _r2) = gorca_mirror::mirror();
        let mut w2 = FuseWriter::with_app(key(1).app, None);
        mirror.apply(
            gorca_model::SnapshotBatch::new(term.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        let _ = &mut m2;
        w2.enqueue(&term, 1);
        run(&mut w2, &mut m2);
        w2.set_plugins(
            service2,
            ScopeSpec {
                app: Arc::from("terminal-app"),
                ..ScopeSpec::default()
            },
        );
        assert!(probe2.opened.lock().unwrap().iter().any(|s| s.has_terminal));
        let _ = probe;
        let _ = jobs2;
    }

    use crate::fact_runtime::{
        FactEngine, FactRuntime, app_scope, extension_identity, simple_descriptor,
    };
    use gorca_fact_api::{AnchorKinds, GrantRequest, Notice, OfferOutcome};
    use gorca_model::fact::{
        Basis, Confidence, Fact, FactValue, PropValue, SourceId, SrcSeq, Subject,
    };
    use gorca_model::sem::{SourceClass, TrustTier};

    fn test_source(engine: &FactEngine, scope: gorca_fact_api::Scope, name: &str) -> SourceId {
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
        let source = engine
            .ensure_source(&descriptor, &identity)
            .expect("source");
        engine.attach_scope(source, scope, grant).expect("attach");
        source
    }

    fn desc_fact(key: NodeKey, text: &str, seq: u64, ttl_ms: Option<u32>) -> Fact {
        Fact {
            subject: Subject::Node(key),
            group: Group::Description.group_code(),
            value: FactValue::Value(PropValue::Description(Arc::from(text))),
            seq: SrcSeq(seq),
            conf: Confidence::from_p_milli(900),
            basis: Basis::None,
            ttl_ms,
        }
    }

    fn desc(w: &FuseWriter, n: u64) -> Option<String> {
        w.entry_of(key(n))
            .and_then(|e| e.sem.description().map(str::to_owned))
    }

    #[test]
    fn runtime_source_fact_admits_and_expires_by_ttl() {
        let app = key(1).app;
        let scope = app_scope(app);
        let engine = FactEngine::with_virtual_clock(1_000);
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(app, None);
        w.set_fact_runtime(FactRuntime::new(engine.clone(), scope));
        let nodes = vec![
            snap(1, None, SemRole::Generic, "root", None),
            snap(2, Some(1), SemRole::Button, "button", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(nodes.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&nodes, 1);
        run(&mut w, &mut mirror);
        assert_eq!(desc(&w, 2), None);
        let source = test_source(&engine, scope, "extdesc");
        let outcome = engine.offer(
            source,
            scope,
            desc_fact(key(2), "derived note", 1, Some(100)),
        );
        assert_eq!(outcome, OfferOutcome::Accepted);
        run(&mut w, &mut mirror);
        assert_eq!(desc(&w, 2).as_deref(), Some("derived note"));
        // The runtime timer wheel emits Expired; the writer's Tick expires the side table and
        // the next fusion drops the stale description.
        engine.advance_clock_ms(200);
        let _ = engine.tick();
        run(&mut w, &mut mirror);
        assert_eq!(desc(&w, 2), None);
        // The side table and runtime agree the register is gone.
        assert_eq!(engine.diagnostics().sources[0].registers, 0);
    }

    #[test]
    fn runtime_source_revoke_quarantine_and_detach_mask_their_facts() {
        for action in ["revoke", "quarantine", "detach"] {
            let label = action;
            let app = key(1).app;
            let scope = app_scope(app);
            let engine = FactEngine::with_virtual_clock(1_000);
            let (mut mirror, _read) = gorca_mirror::mirror();
            let mut w = FuseWriter::with_app(app, None);
            w.set_fact_runtime(FactRuntime::new(engine.clone(), scope));
            let nodes = vec![
                snap(1, None, SemRole::Generic, "root", None),
                snap(2, Some(1), SemRole::Button, "button", None),
            ];
            mirror.apply(
                gorca_model::SnapshotBatch::new(nodes.clone()),
                ApplyOrigin::Reply { issued_at: 1 },
            );
            w.enqueue(&nodes, 1);
            run(&mut w, &mut mirror);
            let source = test_source(&engine, scope, "extctl");
            assert_eq!(
                engine.offer(source, scope, desc_fact(key(2), "note", 1, None)),
                OfferOutcome::Accepted
            );
            run(&mut w, &mut mirror);
            assert_eq!(desc(&w, 2).as_deref(), Some("note"), "{label}");
            match action {
                "revoke" => {
                    engine.user_revoke(source, scope).unwrap();
                    run(&mut w, &mut mirror);
                    assert_eq!(desc(&w, 2), None, "revoked fact leaves");
                    assert_eq!(
                        engine.source_state(source, scope),
                        Some(gorca_fact_api::SourceState::Revoked)
                    );
                    assert!(engine.notices().iter().any(|n| n.notice == Notice::Revoked));
                    // A revoked port rejects further facts.
                    assert!(matches!(
                        engine.offer(source, scope, desc_fact(key(2), "late", 2, None)),
                        OfferOutcome::Rejected(_)
                    ));
                }
                "quarantine" => {
                    for _ in 0..3 {
                        engine.violation(source, scope).unwrap();
                    }
                    run(&mut w, &mut mirror);
                    assert_eq!(desc(&w, 2), None, "quarantined fact is masked");
                    assert_eq!(
                        engine.source_state(source, scope),
                        Some(gorca_fact_api::SourceState::Quarantined)
                    );
                    assert!(
                        engine
                            .notices()
                            .iter()
                            .any(|n| n.notice == Notice::Quarantined)
                    );
                }
                "detach" => {
                    engine.transport_closed(source, scope).unwrap();
                    run(&mut w, &mut mirror);
                    assert_eq!(desc(&w, 2), None, "detached source is masked");
                    // Past the 30 s grace the runtime purges and the engine releases the source.
                    engine.advance_clock_ms(30_001);
                    let _ = engine.tick();
                    run(&mut w, &mut mirror);
                    assert!(engine.health().is_empty(), "purged source released");
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn x10_private_window_subtree_is_secret_sticky_and_does_not_leak_to_a_normal_window() {
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        let nodes = vec![
            snap(1, None, SemRole::Application, "Browser", None),
            snap(2, Some(1), SemRole::Window, "Private Page", None),
            snap(3, Some(2), SemRole::Button, "Private chrome", None),
            snap(4, Some(3), SemRole::StaticText, "private text", None),
            snap(5, Some(1), SemRole::Window, "Normal Page", None),
            snap(6, Some(5), SemRole::Button, "Normal chrome", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(nodes.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&nodes, 1);
        run(&mut w, &mut mirror);
        for n in [2, 3, 4, 5, 6] {
            let e = w.entry_of(key(n)).expect("fused entry");
            assert!(
                !e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
                "node {n} is visible before the window is known private"
            );
        }
        w.mark_private_window(key(2));
        run(&mut w, &mut mirror);
        for n in [2, 3, 4] {
            let e = w.entry_of(key(n)).expect("fused entry");
            assert!(
                e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
                "private window node {n} must be SECRET"
            );
        }
        for n in [5, 6] {
            let e = w.entry_of(key(n)).expect("fused entry");
            assert!(
                !e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
                "normal window node {n} must stay visible"
            );
        }
        // A snapshot arriving later under the private subtree is sticky secret; one under the
        // normal window is not.
        let later = vec![
            snap(7, Some(4), SemRole::StaticText, "later private", None),
            snap(8, Some(6), SemRole::StaticText, "later normal", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(later.clone()),
            ApplyOrigin::Reply { issued_at: 2 },
        );
        w.enqueue(&later, 2);
        run(&mut w, &mut mirror);
        assert!(
            w.entry_of(key(7))
                .unwrap()
                .sem
                .flags
                .contains(gorca_model::sem::SemFlags::SECRET)
        );
        assert!(
            !w.entry_of(key(8))
                .unwrap()
                .sem
                .flags
                .contains(gorca_model::sem::SemFlags::SECRET)
        );
    }

    #[test]
    fn x10_private_window_marks_a_subtree_whose_snapshots_arrived_child_first() {
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        let nodes = vec![
            // Child, intermediate, then the window root: the engine links the orphans when the
            // root arrives and enforcement must still cover the whole subtree.
            snap(12, Some(11), SemRole::StaticText, "deep private", None),
            snap(11, Some(10), SemRole::Button, "middle private", None),
            snap(10, Some(1), SemRole::Window, "Private Window", None),
            snap(1, None, SemRole::Application, "Browser", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(nodes.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.mark_private_window(key(10));
        w.enqueue(&nodes, 1);
        run(&mut w, &mut mirror);
        for n in [10, 11, 12] {
            let e = w.entry_of(key(n)).expect("fused entry");
            assert!(
                e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
                "child-first private node {n} must be SECRET"
            );
        }
    }

    /// B20-M3 regression (reviewer probe P3a): the private frame hint arrives before any snapshot
    /// of the frame itself; a grandchild under a direct child must still be SECRET.
    #[test]
    fn x10_private_mark_before_frame_fused_marks_grandchild() {
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        let app = vec![snap(1, None, SemRole::Application, "Browser", None)];
        mirror.apply(
            gorca_model::SnapshotBatch::new(app.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&app, 1);
        run(&mut w, &mut mirror);
        w.mark_private_window(key(10));
        run(&mut w, &mut mirror);
        let later = vec![
            snap(11, Some(10), SemRole::Button, "Private chrome", None),
            snap(12, Some(11), SemRole::StaticText, "Private page text", None),
            snap(
                13,
                Some(12),
                SemRole::StaticText,
                "Deeper private text",
                None,
            ),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(later.clone()),
            ApplyOrigin::Reply { issued_at: 2 },
        );
        w.enqueue(&later, 2);
        run(&mut w, &mut mirror);
        for n in [11, 12, 13] {
            let e = w.entry_of(key(n)).expect("fused entry");
            assert!(
                e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
                "descendant {n} under the unfused private frame must be SECRET"
            );
        }
    }

    /// B20-M3 regression (reviewer probe P3b): descendants fused while the private frame was
    /// unfused stay SECRET when the frame snapshot finally fuses.
    #[test]
    fn x10_late_private_frame_snapshot_marks_descendants() {
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        let app = vec![snap(1, None, SemRole::Application, "Browser", None)];
        mirror.apply(
            gorca_model::SnapshotBatch::new(app.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&app, 1);
        run(&mut w, &mut mirror);
        w.mark_private_window(key(10));
        run(&mut w, &mut mirror);
        let later = vec![
            snap(11, Some(10), SemRole::Button, "Private chrome", None),
            snap(12, Some(11), SemRole::StaticText, "Private page text", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(later.clone()),
            ApplyOrigin::Reply { issued_at: 2 },
        );
        w.enqueue(&later, 2);
        run(&mut w, &mut mirror);
        let frame = vec![snap(10, Some(1), SemRole::Window, "Private Window", None)];
        mirror.apply(
            gorca_model::SnapshotBatch::new(frame.clone()),
            ApplyOrigin::Reply { issued_at: 3 },
        );
        w.enqueue(&frame, 3);
        run(&mut w, &mut mirror);
        for n in [10, 11, 12] {
            let e = w.entry_of(key(n)).expect("fused entry");
            assert!(
                e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
                "node {n} must stay SECRET after the private frame fuses"
            );
        }
    }

    /// A private frame that is never fused still marks descendants already fused by their
    /// snapshot ancestry, and leaves a sibling normal window visible.
    #[test]
    fn x10_private_mark_without_frame_snapshot_marks_existing_descendants() {
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        let nodes = vec![
            snap(1, None, SemRole::Application, "Browser", None),
            snap(11, Some(10), SemRole::Button, "Private chrome", None),
            snap(12, Some(11), SemRole::StaticText, "Private page text", None),
            snap(20, Some(1), SemRole::Window, "Normal Window", None),
            snap(21, Some(20), SemRole::Button, "Normal chrome", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(nodes.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&nodes, 1);
        run(&mut w, &mut mirror);
        // The frame snapshot 10 is never fused: only the doc hint names it.
        w.mark_private_window(key(10));
        run(&mut w, &mut mirror);
        for n in [11, 12] {
            let e = w.entry_of(key(n)).expect("fused entry");
            assert!(
                e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
                "node {n} under an unfused private frame must be SECRET"
            );
        }
        for n in [20, 21] {
            let e = w.entry_of(key(n)).expect("fused entry");
            assert!(
                !e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
                "normal window node {n} must stay visible"
            );
        }
    }

    /// A child-first chain whose private frame never fuses still gets the whole chain marked
    /// when the node directly under the frame adopts its already-fused descendants.
    #[test]
    fn x10_private_mark_child_first_under_unfused_frame_marks_descendants() {
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        w.mark_private_window(key(10));
        let nodes = vec![
            snap(13, Some(12), SemRole::StaticText, "deep", None),
            snap(12, Some(11), SemRole::StaticText, "middle", None),
            snap(11, Some(10), SemRole::Button, "near", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(nodes.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&nodes, 1);
        run(&mut w, &mut mirror);
        for n in [11, 12, 13] {
            let e = w.entry_of(key(n)).expect("fused entry");
            assert!(
                e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
                "child-first private node {n} must be SECRET"
            );
        }
    }

    #[test]
    fn runtime_rejects_a_fact_on_a_secret_node() {
        let app = key(1).app;
        let scope = app_scope(app);
        let engine = FactEngine::with_virtual_clock(1_000);
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(app, None);
        w.set_fact_runtime(FactRuntime::new(engine.clone(), scope));
        let nodes = vec![
            snap(1, None, SemRole::Generic, "root", None),
            snap(2, Some(1), SemRole::PasswordBox, "", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(nodes.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&nodes, 1);
        run(&mut w, &mut mirror);
        let source = test_source(&engine, scope, "extsecret");
        assert_eq!(
            engine.offer(source, scope, desc_fact(key(2), "secret leak", 1, None)),
            OfferOutcome::Accepted
        );
        run(&mut w, &mut mirror);
        assert_eq!(desc(&w, 2), None, "a secret node never takes a fact");
        assert!(engine.diagnostics().sources[0].metrics.rejected_total() >= 1);
    }

    /// M2-1 (ADR-0031 SC-5, AS-3): `SemRole::Document` (AT-SPI `DocumentFrame`,
    /// `DocumentText`, ...) is itself a document boundary: its subtree is opaque to third-party
    /// application plugins even without a `DocumentWeb` / `Iframe` wrapper, and the first party
    /// still sees it.
    #[test]
    fn a_document_role_is_an_opaque_boundary_for_third_parties() {
        for (tier, sees_inner) in [
            (PluginTier::TrustedThirdParty, false),
            (PluginTier::FirstParty, true),
        ] {
            let (service, _jobs, probe) = svc_full(false, false, tier, None);
            let (mut mirror, _read) = gorca_mirror::mirror();
            let mut w = FuseWriter::with_app(key(1).app, None);
            w.set_plugins(
                service,
                ScopeSpec {
                    app: Arc::from("someapp"),
                    ..ScopeSpec::default()
                },
            );
            let nodes = vec![
                snap(1, None, SemRole::Generic, "root", None),
                snap(2, Some(1), SemRole::Document, "Report", None),
                snap(3, Some(2), SemRole::Button, "Row", Some("watch")),
                snap(4, Some(3), SemRole::StaticText, "text", None),
            ];
            mirror.apply(
                gorca_model::SnapshotBatch::new(nodes.clone()),
                ApplyOrigin::Reply { issued_at: 1 },
            );
            w.enqueue(&nodes, 1);
            run(&mut w, &mut mirror);
            assert_eq!(
                name(&w, 3).as_deref(),
                Some(if sees_inner { "text!" } else { "Row" }),
                "{tier:?}: row inside a Document boundary"
            );
            let seen: Vec<u32> = probe
                .rows
                .lock()
                .unwrap()
                .iter()
                .flat_map(|(_, rows)| rows.iter().copied())
                .collect();
            if sees_inner {
                assert!(seen.contains(&2), "the first party sees the document");
            } else {
                assert!(
                    seen.iter().all(|n| *n < 2),
                    "snapshots exposed the Document subtree: {seen:?}"
                );
            }
        }
    }

    /// M2-2 probe B: a child row whose snapshot parent (`DocumentWeb` root) has not fused yet is
    /// opaque from the first reply (fail closed), so no job runs for it; a change before the root
    /// still runs nothing; fusing the root keeps it opaque. When the unresolved parent turns out
    /// to be outside any boundary, the row becomes visible and its pending change is derived.
    #[test]
    fn a_child_row_is_opaque_until_its_ancestry_resolves() {
        let (service, jobs, probe) = svc_full(false, false, PluginTier::TrustedThirdParty, None);
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        w.set_plugins(
            service,
            ScopeSpec {
                app: Arc::from("somebrowser"),
                ..ScopeSpec::default()
            },
        );
        let row = snap(2, Some(1), SemRole::Button, "Page line", Some("watch"));
        let child = snap(3, Some(2), SemRole::StaticText, "line", None);
        mirror.apply(
            gorca_model::SnapshotBatch::new(vec![Arc::clone(&row), Arc::clone(&child)]),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&[Arc::clone(&row), Arc::clone(&child)], 1);
        run(&mut w, &mut mirror);
        assert_eq!(name(&w, 2).as_deref(), Some("Page line"));
        assert_eq!(*jobs.lock().unwrap(), 0, "unknown parent must fail closed");
        let row_changed = snap(2, Some(1), SemRole::Button, "Page line 2", Some("watch"));
        mirror.apply(
            gorca_model::SnapshotBatch::new(vec![Arc::clone(&row_changed)]),
            ApplyOrigin::Reply { issued_at: 2 },
        );
        w.enqueue(&[row_changed], 2);
        run(&mut w, &mut mirror);
        assert_eq!(*jobs.lock().unwrap(), 0, "still unresolved");
        let root = snap(1, None, SemRole::DocumentWeb, "Page", None);
        mirror.apply(
            gorca_model::SnapshotBatch::new(vec![Arc::clone(&root)]),
            ApplyOrigin::Reply { issued_at: 3 },
        );
        w.enqueue(&[root], 3);
        run(&mut w, &mut mirror);
        assert_eq!(
            *jobs.lock().unwrap(),
            0,
            "under DocumentWeb root: opaque, no job"
        );
        assert_eq!(name(&w, 2).as_deref(), Some("Page line 2"));
        let seen: Vec<u32> = probe
            .rows
            .lock()
            .unwrap()
            .iter()
            .flat_map(|(_, rows)| rows.iter().copied())
            .collect();
        assert!(seen.is_empty(), "no third-party snapshot at all: {seen:?}");

        // Control: an ordinary (non-boundary) parent resolves the same child into visibility.
        let (service2, jobs2, _probe2) =
            svc_full(false, false, PluginTier::TrustedThirdParty, None);
        let (mut mirror2, _read2) = gorca_mirror::mirror();
        let mut w2 = FuseWriter::with_app(key(1).app, None);
        w2.set_plugins(
            service2,
            ScopeSpec {
                app: Arc::from("someapp"),
                ..ScopeSpec::default()
            },
        );
        let row2 = snap(2, Some(1), SemRole::Button, "Page line", Some("watch"));
        let child2 = snap(3, Some(2), SemRole::StaticText, "line", None);
        mirror2.apply(
            gorca_model::SnapshotBatch::new(vec![Arc::clone(&row2), Arc::clone(&child2)]),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w2.enqueue(&[Arc::clone(&row2), Arc::clone(&child2)], 1);
        run(&mut w2, &mut mirror2);
        assert_eq!(*jobs2.lock().unwrap(), 0);
        let root2 = snap(1, None, SemRole::Window, "App", None);
        mirror2.apply(
            gorca_model::SnapshotBatch::new(vec![Arc::clone(&root2)]),
            ApplyOrigin::Reply { issued_at: 2 },
        );
        w2.enqueue(&[root2], 2);
        run(&mut w2, &mut mirror2);
        assert!(*jobs2.lock().unwrap() >= 1, "resolved row is derived");
        assert_eq!(name(&w2, 2).as_deref(), Some("line!"));
    }

    /// M3-3 / merge_probe: a partial LIGHT reply (no ATTRS, no AccessibleId in the record) keeps
    /// the previous row's `class` / `dom_id`; an `accessible-id` watch continues to match and
    /// derive after the refresh.
    #[test]
    fn a_partial_reply_keeps_the_previous_row_attributes_and_watch() {
        let (service, jobs, _probe) = crate::plugin_port::testing::svc_accessible_id(
            "ticket-1",
            PluginTier::TrustedThirdParty,
        );
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        w.set_plugins(
            service,
            ScopeSpec {
                app: Arc::from("someapp"),
                ..ScopeSpec::default()
            },
        );
        let root = snap(1, None, SemRole::Generic, "root", None);
        let row = snap_attrs(
            2,
            Some(1),
            SemRole::Button,
            "Ticket",
            Some("ticket-row"),
            Some("ticket-1"),
            true,
        );
        let text = snap(3, Some(2), SemRole::StaticText, "Hello", None);
        let full = vec![root, row, text];
        mirror.apply(
            gorca_model::SnapshotBatch::new(full.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&full, 1);
        run(&mut w, &mut mirror);
        let first_jobs = *jobs.lock().unwrap();
        assert!(first_jobs >= 1, "accessible-id watch ran");
        assert_eq!(name(&w, 2).as_deref(), Some("Hello!"));
        let before = w.plugin_row_of(key(2)).expect("row projected");
        assert_eq!(before.class.as_deref(), Some("ticket-row"));
        assert_eq!(before.dom_id.as_deref(), Some("ticket-1"));

        // A LIGHT refresh: same node, no ATTRS bit, no class/dom_id in the record, new name.
        let light = snap_attrs(2, Some(1), SemRole::Button, "Ticket 2", None, None, false);
        mirror.apply(
            gorca_model::SnapshotBatch::new(vec![Arc::clone(&light)]),
            ApplyOrigin::Reply { issued_at: 2 },
        );
        w.enqueue(&[light], 2);
        run(&mut w, &mut mirror);
        let after = w.plugin_row_of(key(2)).expect("row still projected");
        assert_eq!(after.class.as_deref(), Some("ticket-row"), "class kept");
        assert_eq!(after.dom_id.as_deref(), Some("ticket-1"), "dom_id kept");
        assert_eq!(
            *jobs.lock().unwrap(),
            first_jobs + 1,
            "accessible-id watch still matched after the partial reply"
        );
        assert_eq!(name(&w, 2).as_deref(), Some("Hello!"));
    }

    /// SF-1 residual / probe D (AP-3, SS-5 deferred): an application scope opens on `Appeared`
    /// before any tree arrives, so a pre-terminal watched row can schedule one third-party job
    /// before the Terminal row fuses. Once the Terminal row fuses, the latch retracts that fact
    /// and later changes schedule no third-party job. The core has no pre-terminal signal that
    /// an application is a terminal, so this window is documented, not closed (12h).
    #[test]
    fn sf1_pre_terminal_rows_can_run_one_third_party_job_until_the_terminal_fuses() {
        let (service, jobs, probe) = svc_full(false, false, PluginTier::TrustedThirdParty, None);
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        w.set_plugins(
            service,
            ScopeSpec {
                app: Arc::from("terminal-app"),
                ..ScopeSpec::default()
            },
        );
        let root = snap(1, None, SemRole::Generic, "root", None);
        let pre = snap(2, Some(1), SemRole::Button, "Title", Some("watch"));
        let text = snap(3, Some(2), SemRole::StaticText, "prompt", None);
        let batch = vec![root, pre, text];
        mirror.apply(
            gorca_model::SnapshotBatch::new(batch.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&batch, 1);
        run(&mut w, &mut mirror);
        let before_terminal = *jobs.lock().unwrap();
        assert!(
            before_terminal >= 1,
            "probe D residual: the pre-terminal row runs a T3 job"
        );
        let seen: Vec<u32> = probe
            .rows
            .lock()
            .unwrap()
            .iter()
            .flat_map(|(_, rows)| rows.iter().copied())
            .collect();
        assert!(
            seen.contains(&1),
            "the pre-terminal watched row was derived"
        );
        let term = snap(4, Some(1), SemRole::Terminal, "Terminal", None);
        mirror.apply(
            gorca_model::SnapshotBatch::new(vec![Arc::clone(&term)]),
            ApplyOrigin::Reply { issued_at: 2 },
        );
        w.enqueue(&[term], 2);
        run(&mut w, &mut mirror);
        assert_eq!(name(&w, 2).as_deref(), Some("Title"), "fact retracted");
        let after_terminal = *jobs.lock().unwrap();
        let changed = snap(2, Some(1), SemRole::Button, "Title 2", Some("watch"));
        mirror.apply(
            gorca_model::SnapshotBatch::new(vec![Arc::clone(&changed)]),
            ApplyOrigin::Reply { issued_at: 3 },
        );
        w.enqueue(&[changed], 3);
        run(&mut w, &mut mirror);
        assert_eq!(
            *jobs.lock().unwrap(),
            after_terminal,
            "no job after the terminal"
        );
    }

    /// SF-7 / SF-6: after a terminal row a writer reset (table rebuild) reopens the scope with
    /// `has_terminal` and an empty opaque set; the terminal latch survives and no pre-existing
    /// or new watched row schedules third-party work.
    #[test]
    fn a_terminal_latch_survives_a_writer_reset_and_reopen() {
        let (service, jobs, probe) = svc_full(false, false, PluginTier::TrustedThirdParty, None);
        let (mut mirror, _read) = gorca_mirror::mirror();
        let mut w = FuseWriter::with_app(key(1).app, None);
        w.set_plugins(
            service,
            ScopeSpec {
                app: Arc::from("terminal-app"),
                ..ScopeSpec::default()
            },
        );
        let nodes = vec![
            snap(1, None, SemRole::Generic, "root", None),
            snap(2, Some(1), SemRole::Button, "Run", Some("watch")),
            snap(3, Some(2), SemRole::StaticText, "go", None),
            snap(4, Some(1), SemRole::Terminal, "Terminal", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(nodes.clone()),
            ApplyOrigin::Reply { issued_at: 1 },
        );
        w.enqueue(&nodes, 1);
        run(&mut w, &mut mirror);
        let after_terminal = *jobs.lock().unwrap();
        assert!(w.has_terminal());
        w.reset();
        run(&mut w, &mut mirror);
        {
            let opened = probe.opened.lock().unwrap();
            assert!(opened.len() >= 2, "scope reopened after reset");
            assert!(
                opened.last().is_some_and(|s| s.has_terminal),
                "reopened scope carries the terminal latch"
            );
        }
        // A watched row fused after the reset still runs no third-party job.
        let fresh = vec![
            snap(10, None, SemRole::Generic, "root", None),
            snap(11, Some(10), SemRole::Button, "Run", Some("watch")),
            snap(12, Some(11), SemRole::StaticText, "go", None),
        ];
        mirror.apply(
            gorca_model::SnapshotBatch::new(fresh.clone()),
            ApplyOrigin::Reply { issued_at: 2 },
        );
        w.enqueue(&fresh, 2);
        run(&mut w, &mut mirror);
        assert_eq!(
            *jobs.lock().unwrap(),
            after_terminal,
            "no third-party job after reset on a terminal app"
        );
    }
}
