// SPDX-License-Identifier: GPL-3.0-or-later
//! The document actor's fusion stage (M22a-C2, ADR-0022 SM-8, ADR-0024 H-7).
//!
//! The document actor is the single writer of its nodes, so it is where `FUSE` runs. The source
//! delivers normalised records ([`gorca_model::SrcNode::rec`], built by the normaliser in the
//! source crate, never here); this stage mirrors the source's tree into a [`gorca_fuse::Ivm`],
//! feeds every record as the `atspi` primary's registers, and answers "what is the fused entry
//! of this source node". The translator asks it while it builds the mirror, so the entry
//! (`Arc<SemEntry>`) is part of the node's [`gorca_doc::web::NodeData`] when the batch is
//! published: fusion lands in the left-right back copy, never after the swap.
//!
//! # Timeline
//!
//! Registers keep the newest write per source (Lemma 1), so every write carries a sequence number
//! on the actor timeline: a batch is `2n` for the `n`-th flush; a fact issued while `t` batches
//! had been flushed (a focus fetch of a web node forwarded by the app actor, SM-8) is `2t + 1`,
//! newer than the batch that produced revision `t` and older than the next one.
//!
//! # Structure
//!
//! The Ivm follows the source's complete child lists (SL-4), not the mirror: placeholders, caps
//! and the translator's orphan handling stay the translator's business. A node listed before its
//! own upsert exists in the engine but is not alive (no life register) until the upsert arrives.
//! Everything the source sends is untrusted (SL-3): the node count is capped and every engine
//! error is counted, never propagated.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_doc_source_api::FuseSetup;
use gorca_doc_source_api::limits::{MAX_CHILDREN, MAX_DOC_NODES};
use gorca_fact_api::{SliceBudget, WriterKey};
use gorca_fuse::{
    AnchorId, Budget, FactIn, Grant, Input, Ivm, NoPatches, NodeIdx, Payload, PrimarySlot,
    QuirkSet, SourceInfo, SourceState, Val, Write,
};
use gorca_model::fact::{Basis, SourceId};
use gorca_model::sem::{Group, SemEntry, SemRole, SrcRecord};
use gorca_model::sem::{SemFlags, SourceClass, TrustTier};
use gorca_model::{AppId, ConnectorId, DocDelta, DocHint, NodeKey, SrcNode, SrcNodeId};

use crate::fact_runtime::{
    FactNodeIndex, FactRuntime, WriterLookup, doc_idx_of, doc_node_key, doc_scope,
};
use crate::hints::PluginHints;
use crate::plugin_port::{
    FactOp, PluginBridge, PluginService, PluginSources, Row, ScopeSpec, Tree, now_ns,
};

/// Work one run of the engine may do before the actor goes back to its queues.
const BATCH_BUDGET: Duration = Duration::from_millis(2);

/// The AT-SPI primary's register slot.
const ATSPI: PrimarySlot = PrimarySlot::P0;

/// Where the translator reads fused entries from.
pub trait SemLookup {
    /// The published entry of a source node, `None` when it is unknown or not alive.
    fn sem(&self, src: SrcNodeId) -> Option<Arc<SemEntry>>;

    /// Whether the node is hidden by the fused existence patch (`facts.hide`, ADR-0026 CR-4):
    /// true for the hidden node and every observed descendant. The translator folds this into
    /// `NodeFlags::HIDDEN`.
    fn hidden(&self, _src: SrcNodeId) -> bool {
        false
    }

    /// The input policy an add-on declared for the node (ADR-0032), `None` for nearly every node.
    fn policy(&self, _src: SrcNodeId) -> Option<Arc<gorca_model::NodePolicy>> {
        None
    }

    /// Some node may carry a policy (the translator skips its policy pass otherwise).
    fn has_policies(&self) -> bool {
        false
    }

    /// The list extent claim an add-on made for the node (ADR-0030 RL-2), `None` for nearly every node.
    fn extent(&self, _src: SrcNodeId) -> Option<Arc<gorca_model::NodeExtent>> {
        None
    }

    /// Some node may carry a list extent claim (the translator skips its extent pass otherwise).
    fn has_extents(&self) -> bool {
        false
    }

    /// The offered virtual actions of the node (ADR-0028), `None` for nearly every node. `Sub`
    /// targets are neutral keys (`SrcNodeId` values) the translator maps to its mirror ids.
    fn vacts(&self, _src: SrcNodeId) -> Option<Arc<gorca_model::VActs>> {
        None
    }

    /// Some node may carry virtual actions (the translator skips its vacts pass otherwise).
    fn has_vacts(&self) -> bool {
        false
    }

    /// Resolve the virtual containers declared on the parent `src` (ADR-0029). Members are
    /// source ids in observed sibling order.
    fn groups(&self, _src: SrcNodeId) -> Vec<gorca_model::SynthPlan> {
        Vec::new()
    }

    /// The source parents that currently carry a container declaration.
    fn structure_parents(&self) -> Vec<SrcNodeId> {
        Vec::new()
    }

    /// Some container declaration may be built (the translator runs its structure pass).
    fn has_structure(&self) -> bool {
        false
    }

    /// Count container declarations the writer refused by a bound of SN-6 (the bridge's
    /// `structure_limit` statistic, ADR-0029).
    fn note_structure_limit(&self, _count: u64) {}
}

/// No fusion: every node has no entry.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoSem;

impl SemLookup for NoSem {
    fn sem(&self, _src: SrcNodeId) -> Option<Arc<SemEntry>> {
        None
    }
}

/// Counters of the stage (process-independent: one per document).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FuseStats {
    /// Batches and facts applied.
    pub applies: u64,
    /// Node fusions the engine performed.
    pub fusions: u64,
    /// Engine refusals (unknown node, cycle, duplicate): a hostile or buggy list, never fatal.
    pub errors: u64,
    /// Nodes not added because the document cap was reached.
    pub capped: u64,
}

/// The fusion stage of one document.
#[derive(Debug)]
pub struct FuseStage {
    setup: FuseSetup,
    ivm: Ivm<QuirkSet, NoPatches>,
    ids: HashMap<SrcNodeId, NodeIdx>,
    /// Source id of each engine slot (`None`: free).
    src_of: Vec<Option<SrcNodeId>>,
    /// Whether that source node has a transport key (`local: Some`): only a real observed node
    /// can be a virtual-action pointer target (a RunLayer text run has none).
    src_joined: Vec<bool>,
    free: Vec<u32>,
    root: Option<SrcNodeId>,
    batches: u64,
    /// The navigation id of the document (`Reset { nav_id }`), for URL hints that belong to
    /// the current navigation only.
    nav: Option<u64>,
    stats: FuseStats,
    /// X-5: every source record and synthetic node carries `SemFlags::SECRET`.
    sensitive_app: bool,
    /// X-6 structural detection: source nodes with the password role, modal dialogs, and the
    /// modal dialogs proven to contain a password (whole subtree secret, sticky).
    password_nodes: HashSet<NodeIdx>,
    modal_dialogs: HashSet<NodeIdx>,
    modal_roots: HashSet<NodeIdx>,
    /// Dialogs and windows currently in the document; under a verified Shell scope any dialog
    /// or nested window holding a password is a prompt root even without `modal`.
    prompt_dialogs: HashSet<NodeIdx>,
    prompt_windows: HashSet<NodeIdx>,
    /// The document belongs to the verified Shell.
    shell_prompt: bool,
    /// X-6 marking changed at least one entry to SECRET since the last notice: the published
    /// mirror now differs from any representation field built before the mark, so the Reader
    /// must revoke its cached previews.
    x6_marked: bool,
    /// Sequence of the inferred-label facts (newest wins per node).
    label_seq: u64,
    /// The M23-0 fact runtime this document writer pumps (shared core engine or standalone).
    facts: FactRuntime,
    fact_writer: WriterKey,
    /// The plugin port of this document (M18a), when plugins are enabled.
    plugins: Option<DocPlugins>,
    /// Nodes whose input policy ended without the bridge noticing (the scope closed): the
    /// translator must retire it with the next run.
    policy_retired: Vec<SrcNodeId>,
    /// Nodes whose list extent claim ended with the scope: the translator must retire it.
    extent_retired: Vec<SrcNodeId>,
    /// Nodes whose virtual actions ended with the scope: the translator must retire them.
    vact_retired: Vec<SrcNodeId>,
    /// Declared parents whose resolved structure ended with the scope.
    structure_retired: Vec<SrcNodeId>,
    /// Engine nodes whose published entry currently carries the existence `HIDDEN` flag.
    hidden_nodes: HashSet<NodeIdx>,
    /// Source nodes whose effective hidden flag changed through a parent move; the next run
    /// hands them to the translator.
    hidden_changed: Vec<SrcNodeId>,
    /// Advisory plugin hints/annotations of this document (explicit chooser surfaces only).
    hints: Arc<PluginHints>,
}

/// The document's plugin scope: what opens it, and the open bridge with its engine sources.
struct DocPlugins {
    service: Arc<dyn PluginService>,
    app: Arc<str>,
    engine: u16,
    verified: bool,
    open: Option<(PluginBridge, PluginSources)>,
    /// The document generation (ADR-0031 SC-2): a `Reset` starts a new one. The open scope is
    /// bound to the generation it opened in; nothing of an older one reaches a newer scope
    /// because the scope, its rows and its plugins are all dropped by the reset.
    generation: u64,
    /// The scope was closed because the document left its origin; it stays closed until the
    /// next `Reset` (fail closed: no plugin set is chosen from a mid-document URL change).
    sealed: bool,
    /// Engine nodes that are nested documents or frames (not the document root): the frame
    /// boundaries of SC-3.
    boundaries: std::collections::HashSet<u32>,
    /// The rows of a document whose scope is waiting for its URL (the URL arrives after the first
    /// block, never before it): replayed into the bridge when the scope opens, so the plugins
    /// derive what is already there. Empty unless some plugin matches on URLs.
    waiting: HashMap<u32, Row>,
}

impl std::fmt::Debug for DocPlugins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocPlugins")
            .field("app", &self.app)
            .field("open", &self.open.is_some())
            .finish_non_exhaustive()
    }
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

/// The S0 row of a source node: the primary's observed values and neutral attributes, never a
/// fused entry (PF-2).
/// A record is secret by its role or by the source's mark (`SemFlags::SECRET`).
pub(crate) fn rec_is_secret(rec: &SrcRecord) -> bool {
    Row::is_secret_role(rec.sem.role) || rec.sem.flags.contains(gorca_model::sem::SemFlags::SECRET)
}

fn row_of(n: &SrcNode, force_secret: bool) -> Row {
    match &n.rec {
        Some(rec) => {
            let secret = force_secret || rec_is_secret(rec);
            Row {
                role: rec.sem.role.code(),
                states: crate::plugin_port::state_bits(rec.sem.flags, n.struct_flags()),
                name: rec.name.clone(),
                // What is typed into a secret field is not for a plugin to see or to count.
                text: (!secret).then(|| n.text.clone()).flatten(),
                tag: (!rec.tag.is_empty()).then(|| Arc::from(rec.tag.as_str())),
                class: rec.class.clone(),
                aria_role: rec.aria_role.clone(),
                dom_id: rec.dom_id.clone(),
                secret,
            }
        }
        // A synthetic node (a text run): the text is its content.
        None => Row {
            role: SemRole::StaticText.code(),
            states: crate::plugin_port::state_bits(
                gorca_model::sem::SemFlags::empty(),
                n.struct_flags(),
            ),
            name: n.text.clone(),
            text: (!force_secret).then(|| n.text.clone()).flatten(),
            secret: force_secret,
            ..Row::default()
        },
    }
}

/// The fact source of layout-inferred labels (C3b, ADR-0024 S4): the lowest-trust stratum, so the
/// label fills only a name nothing else gave, and its taint hedges it.
pub const LABEL_SOURCE: SourceId = SourceId {
    slot: 0x4C42,
    generation: 0,
};

/// How long an inferred label stays valid (`Inferred` facts need a TTL); a change of the node's
/// layout revision (`Basis::VisRev`) retires it earlier.
const LABEL_TTL_MS: u64 = 300_000;

/// Confidence of a layout-inferred label (per mille): above the grant floor, below any observed
/// source.
const LABEL_P_MILLI: u16 = 850;

fn engine(setup: &FuseSetup) -> Ivm<QuirkSet, NoPatches> {
    let mut ivm = Ivm::new(setup.profile.clone(), setup.quirks.clone(), NoPatches);
    let info = SourceInfo {
        id: LABEL_SOURCE,
        name: Arc::from("layout-label"),
        class: SourceClass::Inferred,
        tier: TrustTier::T3Untrusted,
        kind_order: 9,
        grant: Grant::standard(),
    };
    // A fresh engine has room for its own sources; a refusal only means no inferred labels.
    if ivm.set_source(info).is_ok() {
        ivm.set_source_state(LABEL_SOURCE, 1, SourceState::Active);
    }
    // Production only: tests and replays keep the drain purely work-based.
    if !cfg!(test) {
        ivm.set_sync_valve(Some(gorca_fuse::SYNC_WALL_VALVE));
    }
    ivm
}

/// Dialog class of an X-6 node.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
enum X6Dialog {
    #[default]
    None,
    Dialog,
    Modal,
}

/// X-6 structural classification of one document node.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct X6Role {
    password: bool,
    dialog: X6Dialog,
    window: bool,
}

/// Standalone app/doc scope for a directly constructed stage (tests); the document actor
/// installs the core's engine and its real `doc_scope`.
const STANDALONE_APP: AppId = AppId {
    connector: ConnectorId(0),
    serial: 0,
};

/// The document writer's node-index view for fact admission (`FactNodeIndex` over its source
/// node slots; the key namespaces document engine nodes with `DOC_KEY_BIT`).
struct DocNodeIndex<'a> {
    app: AppId,
    ids: &'a HashMap<SrcNodeId, NodeIdx>,
    src_of: &'a [Option<SrcNodeId>],
    sensitive: bool,
}

impl FactNodeIndex for DocNodeIndex<'_> {
    fn key_of(&self, idx: NodeIdx) -> Option<NodeKey> {
        let slot = self.src_of.get(idx.0 as usize).copied().flatten()?;
        if self.ids.get(&slot) != Some(&idx) {
            return None;
        }
        Some(doc_node_key(self.app, idx))
    }

    fn idx_of(&self, key: NodeKey) -> Option<NodeIdx> {
        if key.app != self.app {
            return None;
        }
        let idx = doc_idx_of(key)?;
        self.src_of
            .get(idx.0 as usize)
            .copied()
            .flatten()
            .filter(|slot| self.ids.get(slot) == Some(&idx))?;
        Some(idx)
    }

    fn sensitive_all(&self) -> bool {
        self.sensitive
    }
}

impl FuseStage {
    pub fn new(setup: FuseSetup) -> FuseStage {
        let facts = FactRuntime::standalone(doc_scope(STANDALONE_APP, 0));
        let fact_writer = WriterKey::of(facts.scope);
        FuseStage {
            ivm: engine(&setup),
            setup,
            ids: HashMap::new(),
            src_of: Vec::new(),
            src_joined: Vec::new(),
            free: Vec::new(),
            root: None,
            batches: 0,
            nav: None,
            stats: FuseStats::default(),
            sensitive_app: false,
            password_nodes: HashSet::new(),
            modal_dialogs: HashSet::new(),
            modal_roots: HashSet::new(),
            prompt_dialogs: HashSet::new(),
            prompt_windows: HashSet::new(),
            shell_prompt: false,
            x6_marked: false,
            label_seq: 0,
            facts,
            fact_writer,
            plugins: None,
            policy_retired: Vec::new(),
            extent_retired: Vec::new(),
            vact_retired: Vec::new(),
            structure_retired: Vec::new(),
            hidden_nodes: HashSet::new(),
            hidden_changed: Vec::new(),
            hints: Arc::new(PluginHints::new()),
        }
    }

    /// Attach the document's shared advisory-hint store (explicit chooser surfaces only).
    #[must_use]
    pub fn with_hints(mut self, hints: Arc<PluginHints>) -> FuseStage {
        self.hints = hints;
        self
    }

    /// The advisory-hint store of this document.
    #[cfg(test)]
    #[allow(dead_code)]
    #[must_use]
    pub fn hints(&self) -> Arc<PluginHints> {
        Arc::clone(&self.hints)
    }

    /// True when `idx` or one of its engine ancestors currently carries the existence `HIDDEN`
    /// flag (a plugin `facts.hide`). O(1) when nothing is hidden.
    fn effective_hidden_idx(&self, idx: NodeIdx) -> bool {
        if self.hidden_nodes.is_empty() {
            return false;
        }
        let max_hops =
            usize::try_from(gorca_doc_source_api::limits::MAX_DEPTH).unwrap_or(usize::MAX);
        let mut cur = Some(idx);
        for _ in 0..=max_hops {
            let Some(x) = cur else { return false };
            if self.hidden_nodes.contains(&x) {
                return true;
            }
            cur = self.ivm.parent(x);
        }
        false
    }

    /// Append the source ids of `root` and every engine descendant to `out`.
    fn collect_subtree_srcs(&self, root: NodeIdx, out: &mut Vec<SrcNodeId>) {
        let mut stack = vec![root];
        while let Some(x) = stack.pop() {
            if let Some(src) = self.src_of.get(x.0 as usize).copied().flatten() {
                out.push(src);
            }
            stack.extend_from_slice(self.ivm.children(x));
        }
    }

    /// Install the core's shared fact runtime for this document's pinned scope.
    #[must_use]
    pub fn with_fact_runtime(mut self, facts: FactRuntime) -> FuseStage {
        self.fact_writer = WriterKey::of(facts.scope);
        self.facts = facts;
        self
    }

    /// Register a non-blocking wake callback of this document's writer.
    pub fn register_wake(
        &self,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> crate::fact_runtime::WakeGuard {
        self.facts.engine.register_wake(self.fact_writer, wake)
    }

    /// The document actor is retiring: detach the scope's sources and drop queued events.
    pub fn close(&mut self) {
        if let Some(pl) = self.plugins.as_mut() {
            pl.open = None;
        }
        self.hints.clear();
        self.facts.engine.close_scope(self.facts.scope);
    }

    /// Mark every node of the document secret (ADR-0002 X-5). Set before the first batch.
    #[must_use]
    pub fn with_sensitive_app(mut self, on: bool) -> FuseStage {
        self.sensitive_app = on;
        self
    }

    /// The document belongs to the verified Shell: recognise its real prompt shapes (polkit
    /// dialogs and the nested lock window carry no `modal` state) as X-6 roots.
    #[must_use]
    pub fn with_shell_prompt(mut self, on: bool) -> FuseStage {
        self.shell_prompt = on;
        self
    }

    /// Whether X-6 marked at least one entry SECRET since the last [`Self::take_x6_marked`].
    pub fn x6_marked(&self) -> bool {
        self.x6_marked
    }

    /// Take the X-6 marker of the last writes: true when X-6 changed at least one entry to
    /// SECRET since the previous call (the Reader must invalidate derived previews). The marker
    /// stays set while the engine still has fused entries pending publication, so a partial
    /// publish never leaves a pre-secret field cached after the rest of the marks land.
    pub fn take_x6_marked(&mut self) -> bool {
        if !self.x6_marked {
            return false;
        }
        if self.ivm.pending() == 0 {
            self.x6_marked = false;
        }
        true
    }

    /// Live X-5 reload: the application has been added to the sensitive-app denylist while this
    /// document is open. Mark every source record already in the engine SECRET and return their
    /// ids so the translator can patch the mirror; later records are marked by `write`/`upsert`.
    pub fn mark_sensitive_app(&mut self) -> Vec<SrcNodeId> {
        if self.sensitive_app {
            return Vec::new();
        }
        self.sensitive_app = true;
        let seq = self.batches.saturating_mul(2).saturating_add(1);
        let nodes: Vec<NodeIdx> = self.ids.values().copied().collect();
        let mut inputs: Vec<Input> = Vec::with_capacity(nodes.len());
        for n in nodes {
            if let Some(e) = self.ivm.entry_or_provisional(n) {
                if !e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET) {
                    inputs.push(Input::Obs {
                        node: n,
                        src: ATSPI,
                        seq,
                        write: Write::Val(Val::Flags(
                            e.sem.flags | gorca_model::sem::SemFlags::SECRET,
                        )),
                    });
                }
            } else {
                inputs.push(Input::Obs {
                    node: n,
                    src: ATSPI,
                    seq,
                    write: Write::Val(Val::Flags(gorca_model::sem::SemFlags::SECRET)),
                });
            }
        }
        if !inputs.is_empty() {
            let rep = self.ivm.apply(inputs);
            self.stats.errors += rep.errors.len() as u64;
        }
        // R4-3: plugins already opened over this document still hold pre-reload rows. Mask every
        // open bridge row and URL-waiting row (dropping text, retracting derived facts and
        // invalidating watches/tokens) before the next plugin turn; node rows written later use
        // `self.sensitive_app` in `row_of` and are secret from the start.
        if let Some(pl) = self.plugins.as_mut() {
            if let Some((b, _)) = pl.open.as_mut() {
                b.mask_all_secret();
            }
            for row in pl.waiting.values_mut() {
                row.secret = true;
                row.text = None;
            }
        }
        self.apply_plugin_ops();
        let mut changed = self.run();
        changed.extend(self.ids.keys().copied());
        changed.sort_unstable_by_key(|s| s.0);
        changed.dedup();
        changed
    }

    /// Enable plugins for this document: `app` is the core's application identity. The scope
    /// opens when the document's URL is known (or at once when no loaded manifest has a URL
    /// glob).
    #[must_use]
    pub fn with_plugins(
        mut self,
        service: Arc<dyn PluginService>,
        app: Arc<str>,
        engine: u16,
        verified: bool,
    ) -> FuseStage {
        self.plugins = Some(DocPlugins {
            service,
            app,
            engine,
            verified,
            open: None,
            generation: 0,
            sealed: false,
            boundaries: std::collections::HashSet::new(),
            waiting: HashMap::new(),
        });
        self
    }

    /// Open (or re-open) the plugin scope for `url`. A scope that is already open stays: a
    /// route change inside a document never swaps the plugin set (ADR-0026 gap, M18a-5).
    fn open_plugins(&mut self, url: Option<&Arc<str>>) {
        let Some(pl) = self.plugins.as_mut() else {
            return;
        };
        if pl.open.is_some() || pl.sealed {
            return;
        }
        let scope = ScopeSpec {
            app: Arc::clone(&pl.app),
            url: if pl.service.wants_url() {
                url.cloned()
            } else {
                None
            },
            engine: pl.engine,
            verified: pl.verified,
            doc: true,
            generation: pl.generation,
            evidence: gorca_model::IdentityEvidence::Unknown,
            same_uid: false,
            has_terminal: false,
        };
        if pl.service.wants_url() && scope.url.is_none() {
            return;
        }
        let Some(runner) = pl.service.open(&scope, Arc::new(|| {})) else {
            return;
        };
        let metas = runner.plugins().to_vec();
        let specs = runner.fact_sources(self.facts.engine.grant_policy());
        let structure_on = pl.service.structure_enabled();
        let mut bridge = PluginBridge::new(runner, pl.service.governor(), scope);
        bridge.set_structure_enabled(structure_on);
        // A scope that opens late (the URL came after the first block) learns what is there.
        let mut rows: Vec<(u32, Row)> = pl.waiting.drain().collect();
        rows.sort_by_key(|(k, _)| *k);
        for (k, row) in rows {
            bridge.upsert(k, row);
        }
        if let Some(root) = self.root.and_then(|r| self.ids.get(&r)) {
            bridge.set_root(root.0);
        }
        let engine = self.facts.engine.clone();
        let facts_scope = self.facts.scope;
        let sources = PluginSources::register(&engine, facts_scope, &metas, specs);
        pl.open = Some((bridge, sources));
    }

    /// Close the open scope because the document left the origin it opened for: the plugins are
    /// masked (every fact they gave is retracted), their actors stop, and no scope opens again
    /// until the next `Reset`.
    fn close_scope(&mut self) {
        let Some(pl) = self.plugins.as_mut() else {
            return;
        };
        pl.sealed = true;
        pl.waiting.clear();
        let Some((mut bridge, mut sources)) = pl.open.take() else {
            return;
        };
        // Every input policy ends with its scope (IP-I6): name the nodes so the mirror drops it.
        self.policy_retired.extend(
            bridge
                .policy_nodes()
                .into_iter()
                .filter_map(|n| self.src_of.get(n as usize).copied().flatten()),
        );
        let mut retired_extent = bridge.extent_nodes();
        retired_extent.extend(bridge.take_extent_dirty());
        self.extent_retired.extend(
            retired_extent
                .into_iter()
                .filter_map(|n| self.src_of.get(n as usize).copied().flatten()),
        );
        let mut retired_vacts = bridge.vacts_nodes();
        retired_vacts.extend(bridge.take_vact_dirty());
        self.vact_retired.extend(
            retired_vacts
                .into_iter()
                .filter_map(|n| self.src_of.get(n as usize).copied().flatten()),
        );
        let mut retired_groups = bridge.structure_parents();
        retired_groups.extend(bridge.take_structure_dirty());
        self.structure_retired.extend(
            retired_groups
                .into_iter()
                .filter_map(|n| self.src_of.get(n as usize).copied().flatten()),
        );
        for m in bridge.metas() {
            self.ivm.clear_computed_source(&m.name);
        }
        drop(bridge);
        sources.release();
        self.hints.clear();
        let _ = self.pump_facts();
    }

    /// Recompute the nodes behind a frame boundary (SC-3) and hand them to the bridge.
    fn sync_opaque(&mut self) {
        let Some(pl) = self.plugins.as_mut() else {
            return;
        };
        let Some((bridge, _)) = pl.open.as_mut() else {
            return;
        };
        if pl.boundaries.is_empty() && bridge.opaque_len() == 0 {
            return;
        }
        let mut set = crate::plugin_port::FastSet::default();
        let mut stack: Vec<NodeIdx> = pl
            .boundaries
            .iter()
            .map(|b| NodeIdx(*b))
            .filter(|b| self.ivm.contains(*b))
            .collect();
        while let Some(n) = stack.pop() {
            if set.insert(n.0) {
                stack.extend_from_slice(self.ivm.children(n));
            }
        }
        bridge.set_opaque(set);
    }

    fn bridge(&mut self) -> Option<&mut PluginBridge> {
        self.plugins
            .as_mut()
            .and_then(|p| p.open.as_mut())
            .map(|(b, _)| b)
    }

    /// Offer the bridge's fact operations on their runtime ports; computed S1 patches go
    /// straight to the engine's deterministic patch layer.
    fn apply_plugin_ops(&mut self) {
        let idx = DocNodeIndex {
            app: self.facts.scope.app,
            ids: &self.ids,
            src_of: &self.src_of,
            sensitive: self.sensitive_app,
        };
        let Some((bridge, sources)) = self.plugins.as_mut().and_then(|p| p.open.as_mut()) else {
            return;
        };
        let ops: Vec<FactOp> = bridge.take_ops();
        let mut engine_ops = Vec::with_capacity(ops.len());
        for op in ops {
            match op {
                FactOp::Hint { node, entry, .. } => {
                    if let Some(src) = self.src_of.get(node as usize).copied().flatten() {
                        self.hints.set(src, entry);
                    }
                }
                FactOp::HintRetract {
                    node,
                    source,
                    group,
                    ..
                } => {
                    if let Some(src) = self.src_of.get(node as usize).copied().flatten() {
                        self.hints.retract(src, group, &source);
                    }
                }
                FactOp::HintClear { source, .. } => self.hints.clear_source(&source),
                other @ (FactOp::Patch { .. }
                | FactOp::Inferred { .. }
                | FactOp::Retract { .. }
                | FactOp::Mask { .. }
                | FactOp::Unmask { .. }) => engine_ops.push(other),
            }
        }
        if !engine_ops.is_empty() {
            sources.apply(&mut self.ivm, &idx, engine_ops);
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
            let idx = DocNodeIndex {
                app: scope.app,
                ids: &self.ids,
                src_of: &self.src_of,
                sensitive: self.sensitive_app,
            };
            published.extend(engine.apply_events(&mut self.ivm, &events, &idx, now));
        }
        {
            let idx = DocNodeIndex {
                app: scope.app,
                ids: &self.ids,
                src_of: &self.src_of,
                sensitive: self.sensitive_app,
            };
            let lookup = WriterLookup::new(&self.ivm, &idx, scope);
            engine.retry_parked(writer, &lookup);
            let _ = engine.pump(writer, &lookup, SliceBudget::default());
        }
        let events = engine.take_events(writer);
        if !events.is_empty() {
            let idx = DocNodeIndex {
                app: scope.app,
                ids: &self.ids,
                src_of: &self.src_of,
                sensitive: self.sensitive_app,
            };
            published.extend(engine.apply_events(&mut self.ivm, &events, &idx, now));
        }
        published
    }

    fn fact_pending(&self) -> bool {
        self.facts.engine.pending(self.fact_writer)
            || self.facts.engine.has_events(self.fact_writer)
    }

    /// Plugin work is waiting (dirty nodes to send, replies outstanding).
    fn plugin_work(&self) -> bool {
        self.plugins
            .as_ref()
            .and_then(|p| p.open.as_ref())
            .is_some_and(|(b, _)| b.has_work())
    }

    pub fn stats(&self) -> FuseStats {
        self.stats
    }

    /// Name of the profile the tables came from (logs).
    pub fn profile_name(&self) -> &str {
        &self.setup.name
    }

    /// Source nodes the engine holds.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// The timeline value a fact issued now would carry: the number of batches applied.
    pub fn timeline(&self) -> u64 {
        self.batches
    }

    fn reset(&mut self) {
        self.hints.clear();
        // A new document: the scope closes (its actors stop) and opens again on the new URL.
        if let Some(p) = self.plugins.as_mut() {
            p.waiting.clear();
            p.open = None;
            p.generation += 1;
            p.sealed = false;
            p.boundaries.clear();
        }
        // The old document scope's registrations and attachments belong to the replaced Ivm.
        self.facts.engine.close_scope(self.facts.scope);
        self.structure_retired.clear();
        self.ivm = engine(&self.setup);
        self.ids.clear();
        self.src_of.clear();
        self.src_joined.clear();
        self.free.clear();
        self.root = None;
        self.password_nodes.clear();
        self.modal_dialogs.clear();
        self.modal_roots.clear();
        self.prompt_dialogs.clear();
        self.prompt_windows.clear();
        self.hidden_nodes.clear();
        self.hidden_changed.clear();
    }

    fn alloc(&mut self, src: SrcNodeId) -> Option<NodeIdx> {
        if let Some(n) = self.ids.get(&src) {
            return Some(*n);
        }
        if self.ids.len() >= MAX_DOC_NODES {
            self.stats.capped += 1;
            return None;
        }
        let ix = if let Some(i) = self.free.pop() {
            i
        } else {
            let i = u32::try_from(self.src_of.len()).ok()?;
            self.src_of.push(None);
            self.src_joined.push(false);
            i
        };
        let n = NodeIdx(ix);
        if self.ivm.add_node(n, None).is_err() {
            self.stats.errors += 1;
            self.free.push(ix);
            return None;
        }
        if let Some(slot) = self.src_of.get_mut(ix as usize) {
            *slot = Some(src);
        }
        if let Some(slot) = self.src_joined.get_mut(ix as usize) {
            *slot = false;
        }
        self.ids.insert(src, n);
        Some(n)
    }

    /// Forget the engine slot (the engine already dropped the node).
    fn release(&mut self, n: NodeIdx) {
        self.password_nodes.remove(&n);
        self.modal_dialogs.remove(&n);
        self.modal_roots.remove(&n);
        self.prompt_dialogs.remove(&n);
        self.prompt_windows.remove(&n);
        self.hidden_nodes.remove(&n);
        let mut released = None;
        if let Some(slot) = self.src_of.get_mut(n.0 as usize)
            && let Some(src) = slot.take()
        {
            if let Some(joined) = self.src_joined.get_mut(n.0 as usize) {
                *joined = false;
            }
            self.ids.remove(&src);
            self.free.push(n.0);
            released = Some(src);
        }
        if let Some(src) = released {
            self.hints.clear_node(src);
        }
    }

    /// Remove `n` and its subtree from the engine and the id maps.
    fn remove_subtree(&mut self, n: NodeIdx) {
        let mut all = vec![n];
        let mut i = 0;
        while let Some(&cur) = all.get(i) {
            all.extend_from_slice(self.ivm.children(cur));
            i += 1;
        }
        if self.ivm.remove_subtree(n).is_err() {
            self.stats.errors += 1;
            return;
        }
        for x in all {
            if let Some(pl) = self.plugins.as_mut() {
                pl.waiting.remove(&x.0);
                pl.boundaries.remove(&x.0);
            }
            if let Some(b) = self.bridge() {
                b.remove(x.0);
            }
            self.release(x);
        }
    }

    /// Note a node's role and state for X-6 structural detection.
    fn note_x6_role(&mut self, idx: NodeIdx, role: X6Role) {
        if role.password {
            self.password_nodes.insert(idx);
        } else {
            self.password_nodes.remove(&idx);
        }
        match role.dialog {
            X6Dialog::Dialog => {
                self.prompt_dialogs.insert(idx);
                self.modal_dialogs.remove(&idx);
                self.modal_roots.remove(&idx);
            }
            X6Dialog::Modal => {
                self.prompt_dialogs.insert(idx);
                self.modal_dialogs.insert(idx);
            }
            X6Dialog::None => {
                self.prompt_dialogs.remove(&idx);
                self.modal_dialogs.remove(&idx);
                self.modal_roots.remove(&idx);
            }
        }
        if role.window {
            self.prompt_windows.insert(idx);
        } else {
            self.prompt_windows.remove(&idx);
        }
    }

    /// X-6 role classification from the fused semantic record: a password node, any dialog, a
    /// modal dialog and a window are read from the normalised role and flags, never a legacy
    /// source role.
    fn x6_role(role: SemRole, flags: gorca_model::sem::SemFlags) -> X6Role {
        let password = rec_is_secret(&SrcRecord {
            sem: gorca_model::sem::Semantics {
                role,
                flags,
                ..Default::default()
            },
            ..Default::default()
        });
        let dialog = if matches!(role, SemRole::Dialog | SemRole::AlertDialog) {
            if flags.contains(gorca_model::sem::SemFlags::MODAL) {
                X6Dialog::Modal
            } else {
                X6Dialog::Dialog
            }
        } else {
            X6Dialog::None
        };
        let window = role == SemRole::Window;
        X6Role {
            password,
            dialog,
            window,
        }
    }

    /// Does `idx` (a Window) have another Window above it? The Shell's lock prompt is nested over
    /// its main stage; the outermost window is never treated as a prompt root.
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

    /// X-6: a modal dialog containing a password node excludes its whole subtree. Mark every
    /// descendant secret in the registers (sticky); returns whether anything changed.
    fn enforce_x6(&mut self, seq: u64) {
        if self.password_nodes.is_empty() {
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
                if let Some(e) = self.ivm.entry_or_provisional(n) {
                    if !e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET) {
                        inputs.push(Input::Obs {
                            node: n,
                            src: ATSPI,
                            seq,
                            write: Write::Val(Val::Flags(
                                e.sem.flags | gorca_model::sem::SemFlags::SECRET,
                            )),
                        });
                    }
                } else {
                    inputs.push(Input::Obs {
                        node: n,
                        src: ATSPI,
                        seq,
                        write: Write::Val(Val::Flags(gorca_model::sem::SemFlags::SECRET)),
                    });
                }
            }
        }
        if !inputs.is_empty() {
            self.x6_marked = true;
            let rep = self.ivm.apply(inputs);
            self.stats.errors += rep.errors.len() as u64;
        }
        // Rows sent to plugins when the nodes arrived may still hold text from before the
        // password made the dialog secret: mask them before plugins run in this turn.
        if let Some(pl) = self.plugins.as_mut() {
            for n in seen {
                match pl.open.as_mut() {
                    Some((b, _)) => {
                        b.mask_secret(n.0);
                    }
                    None => {
                        if let Some(row) = pl.waiting.get_mut(&n.0) {
                            row.secret = true;
                            row.text = None;
                        }
                    }
                }
            }
        }
    }

    /// Write a record's known groups as the `atspi` primary's registers at `seq`. The record's
    /// HTML `id` goes to the engine too: a document-source record is the whole attribute list
    /// (no `id` there means the node has none), a focus-fetch record is not (it never carries
    /// the `id`, so it must not clear the one the document source reported).
    fn write(&mut self, node: NodeIdx, rec: &SrcRecord, seq: u64, whole_node: bool) {
        let forced;
        let rec = if self.sensitive_app && !rec_is_secret(rec) {
            forced = gorca_model::with_secret_record(rec);
            &forced
        } else {
            rec
        };
        let writes = writes_of(rec);
        let mut inputs: Vec<Input> = Vec::with_capacity(writes.len() + 2);
        inputs.push(Input::Life {
            node,
            src: ATSPI,
            seq,
            alive: true,
        });
        if whole_node || rec.dom_id.is_some() {
            inputs.push(Input::Attr {
                node,
                seq,
                id: rec.dom_id.clone(),
            });
        }
        inputs.extend(writes.into_iter().map(|write| Input::Obs {
            node,
            src: ATSPI,
            seq,
            write,
        }));
        let rep = self.ivm.apply(inputs);
        self.stats.errors += rep.errors.len() as u64;
    }

    fn upsert(&mut self, n: &SrcNode, seq: u64) {
        let Some(ix) = self.alloc(n.id) else { return };
        if let Some(joined) = self.src_joined.get_mut(ix.0 as usize) {
            *joined = n.local.is_some();
        }
        let is_root = self.root == Some(n.id);
        if let Some(pl) = self.plugins.as_mut() {
            // A nested document or frame is a boundary a third party does not see across.
            let frame = n
                .rec
                .as_ref()
                .is_some_and(|r| matches!(r.sem.role, SemRole::DocumentWeb | SemRole::Iframe));
            if frame && !is_root {
                pl.boundaries.insert(ix.0);
            } else {
                pl.boundaries.remove(&ix.0);
            }
            match pl.open.as_mut() {
                Some((b, _)) => {
                    b.upsert(ix.0, row_of(n, self.sensitive_app));
                    if is_root {
                        b.set_root(ix.0);
                    }
                }
                None if pl.service.wants_url() && !pl.sealed => {
                    pl.waiting.insert(ix.0, row_of(n, self.sensitive_app));
                }
                None => {}
            }
        }
        if let Some(rec) = &n.rec {
            let role = Self::x6_role(rec.sem.role, rec.sem.flags);
            self.note_x6_role(ix, role);
            self.write(ix, rec, seq, true);
            return;
        }
        // A synthetic node (a text run): the text is its content.
        let mut rec = SrcRecord::default();
        rec.sem.role = SemRole::StaticText;
        rec.known.set(Group::Role, true);
        if let Some(t) = &n.text {
            rec.name = Some(Arc::clone(t));
            rec.known.set(Group::Name, true);
        }
        let role = Self::x6_role(rec.sem.role, rec.sem.flags);
        if self.sensitive_app || role.password {
            rec.sem.flags.insert(gorca_model::sem::SemFlags::SECRET);
            rec.known.set(Group::Flags, true);
        }
        self.note_x6_role(ix, role);
        self.write(ix, &rec, seq, true);
    }

    fn set_children(&mut self, parent: SrcNodeId, list: &[SrcNodeId], detached: &mut Vec<NodeIdx>) {
        let Some(p) = self.alloc(parent) else { return };
        let mut kids: Vec<NodeIdx> = Vec::with_capacity(list.len().min(MAX_CHILDREN));
        for c in list.iter().take(MAX_CHILDREN) {
            if let Some(k) = self.alloc(*c) {
                kids.push(k);
            }
        }
        let before: Vec<NodeIdx> = self.ivm.children(p).to_vec();
        let hidden_before: Vec<(NodeIdx, bool)> = kids
            .iter()
            .map(|k| (*k, self.effective_hidden_idx(*k)))
            .collect();
        if self.ivm.set_children(p, &kids).is_err() {
            self.stats.errors += 1;
            return;
        }
        if before != kids
            && let Some(b) = self.bridge()
        {
            b.touch(p.0);
        }
        let mut moved_hidden: Vec<NodeIdx> = Vec::new();
        for (k, was) in hidden_before {
            if self.ivm.contains(k)
                && self.ivm.parent(k).is_some()
                && was != self.effective_hidden_idx(k)
            {
                moved_hidden.push(k);
            }
        }
        let mut changed_src: Vec<SrcNodeId> = Vec::new();
        for k in moved_hidden {
            self.collect_subtree_srcs(k, &mut changed_src);
        }
        self.hidden_changed.extend(changed_src);
        detached.extend(before.into_iter().filter(|c| self.ivm.parent(*c).is_none()));
    }

    /// Apply one settled batch (the same deltas the translator applies) and run the engine.
    /// Returns the source nodes whose entry changed (an entry that equals the published one is
    /// cut off by the engine and not listed).
    pub fn apply(&mut self, batch: &[DocDelta]) -> Vec<SrcNodeId> {
        self.batches += 1;
        self.stats.applies += 1;
        let seq = 2 * self.batches;
        // A new document: everything of the batch belongs to it, like the translator's reset.
        // A URL hint belongs to the navigation it was read for: one from another navigation
        // is ignored (a stale URL read must not open a scope for the new page).
        let mut reset_root = None;
        let mut url: Option<Arc<str>> = None;
        let mut nav = self.nav;
        for d in batch {
            match d {
                DocDelta::Reset { root, nav_id } => {
                    if nav.is_some_and(|n| n != *nav_id) {
                        url = None;
                    }
                    nav = Some(*nav_id);
                    reset_root = Some(*root);
                }
                DocDelta::Hint(DocHint::RouteChanged { url: u, nav_id }) => {
                    if nav.is_some_and(|n| n != *nav_id) {
                        continue;
                    }
                    url = Some(Arc::clone(u));
                }
                DocDelta::Upsert(_)
                | DocDelta::Children { .. }
                | DocDelta::Text { .. }
                | DocDelta::Removed(_)
                | DocDelta::Hint(
                    DocHint::Scrolled | DocHint::Visited(_) | DocHint::PrivateWindow { .. },
                )
                | DocDelta::Settled { .. } => {}
            }
        }
        self.nav = nav;
        if let Some(root) = reset_root {
            self.reset();
            self.root = Some(root);
        }
        if self.plugins.is_some() {
            // A document that now reports another origin than its open scope was opened for
            // closes that scope before anything of it is shown to a plugin (SC-2).
            if let Some(u) = url.as_ref()
                && let Some(pl) = self.plugins.as_ref()
                && let Some((b, _)) = pl.open.as_ref()
                && !pl.service.scope_holds(b.scope(), u)
            {
                self.close_scope();
            }
            self.open_plugins(url.as_ref());
            if let Some(b) = self.bridge() {
                b.begin_turn();
            }
        }
        for d in batch {
            if let DocDelta::Upsert(nodes) = d {
                for n in nodes {
                    self.upsert(n, seq);
                }
            }
        }
        // The last list of a parent wins (as in the translator).
        let mut lists: HashMap<SrcNodeId, &[SrcNodeId]> = HashMap::new();
        let mut order: Vec<SrcNodeId> = Vec::new();
        for d in batch {
            if let DocDelta::Children { parent, children } = d
                && lists.insert(*parent, children.as_slice()).is_none()
            {
                order.push(*parent);
            }
        }
        let mut detached: Vec<NodeIdx> = Vec::new();
        for p in order {
            if let Some(list) = lists.get(&p) {
                self.set_children(p, list, &mut detached);
            }
        }
        // Dropped from a list and not taken by another: gone (the translator reaps these).
        for n in detached {
            if self.is_root(n) || self.ivm.parent(n).is_some() || !self.ivm.contains(n) {
                continue;
            }
            self.remove_subtree(n);
        }
        for d in batch {
            if let DocDelta::Removed(ids) = d {
                for id in ids {
                    let Some(n) = self.ids.get(id).copied() else {
                        continue;
                    };
                    // A node a list kept stays (removals only take what nothing kept).
                    if self.is_root(n) || self.ivm.parent(n).is_some() {
                        continue;
                    }
                    self.remove_subtree(n);
                }
            }
        }
        self.sync_opaque();
        self.enforce_x6(seq);
        self.plugin_background();
        self.run()
    }

    /// Send the dirty watched nodes to their plugins (no wait) and apply what has arrived.
    fn plugin_background(&mut self) {
        if let Some((bridge, _)) = self.plugins.as_mut().and_then(|p| p.open.as_mut()) {
            bridge.background(&IvmTree(&self.ivm));
        }
        self.apply_plugin_ops();
    }

    /// Write a record the app actor fetched for a node of this document (a focus fetch of a web
    /// node, SM-8) at `2 * issued_at + 1`. `None` when the node is not in the engine.
    pub fn fact(
        &mut self,
        src: SrcNodeId,
        rec: &SrcRecord,
        issued_at: u64,
    ) -> Option<Vec<SrcNodeId>> {
        let t0 = now_ns();
        let n = self.ids.get(&src).copied()?;
        self.stats.applies += 1;
        // The focus chain (the fetched node and its ancestors, nearest first) fuses first.
        let mut chain = vec![n];
        let mut cur = n;
        while let Some(p) = self.ivm.parent(cur) {
            chain.push(p);
            cur = p;
            if chain.len() > 64 {
                break;
            }
        }
        self.ivm.set_focus_chain(&chain);
        let role = Self::x6_role(rec.sem.role, rec.sem.flags);
        self.note_x6_role(n, role);
        self.write(n, rec, 2 * issued_at + 1, false);
        self.enforce_x6(2 * issued_at + 1);
        if let Some((bridge, _)) = self.plugins.as_mut().and_then(|p| p.open.as_mut()) {
            // The start of this writer turn: the bounded wait is measured from here.
            bridge.begin_turn();
            let ids: Vec<u32> = chain.iter().map(|c| c.0).collect();
            bridge.interactive(&ids, &IvmTree(&self.ivm), t0);
        }
        self.apply_plugin_ops();
        Some(self.run())
    }

    /// Admit the label inferred from the layout for the nameless node `src` as an S4 fact: it
    /// fills the name only while nothing better exists, carries the T3 taint (so the entry is
    /// hedged) and is valid for the layout revision the node has now. `None` when the node is
    /// not in the engine.
    pub fn infer_label(&mut self, src: SrcNodeId, text: &str) -> Option<Vec<SrcNodeId>> {
        let n = *self.ids.get(&src)?;
        let anchor = AnchorId::Node(n);
        self.label_seq += 1;
        let fact = FactIn {
            source: LABEL_SOURCE,
            group: Group::Name.group_code(),
            seq: self.label_seq,
            payload: Payload::Sem(Write::Val(Val::Name(Arc::from(text)))),
            p_milli: LABEL_P_MILLI,
            basis: Basis::VisRev(self.ivm.vis_rev(n)),
            bind_gen: self.ivm.resolve_anchor(&anchor).generation,
            admitted_at_ms: self.facts.engine.now_ms(),
            ttl_ms: Some(LABEL_TTL_MS),
            anchor,
        };
        let rep = self.ivm.apply([Input::Fact(Box::new(fact))]);
        self.stats.errors += rep.errors.len() as u64;
        Some(self.run())
    }

    fn is_root(&self, n: NodeIdx) -> bool {
        self.root
            .and_then(|r| self.ids.get(&r))
            .is_some_and(|r| *r == n)
    }

    /// Fusions still owed after a budgeted run (dirty nodes, background dependents and the
    /// fact runtime's pending facts/events).
    pub fn pending(&self) -> usize {
        self.ivm.pending() + usize::from(self.plugin_work()) + usize::from(self.fact_pending())
    }

    /// Follow a live `report.synthetic_structure` change (SF-8): the open scope's bridge is
    /// updated before the next structure pass, so disabling dissolves the existing levels and
    /// enabling builds the declared ones in the same document.
    pub fn sync_structure_enabled(&mut self) {
        let Some(pl) = self.plugins.as_mut() else {
            return;
        };
        let on = pl.service.structure_enabled();
        let Some((bridge, _)) = pl.open.as_mut() else {
            return;
        };
        if bridge.structure_enabled() != on {
            bridge.set_structure_enabled(on);
        }
    }

    /// Continue the fusion the last run left (one more budget); returns the entries that changed.
    pub fn step(&mut self) -> Vec<SrcNodeId> {
        // Late replies of the plugin actors are admitted here, in this writer's own turn
        // (refinements after the first utterance, LB-4).
        if let Some(b) = self.bridge() {
            b.begin_turn();
        }
        self.plugin_background();
        self.run()
    }

    /// One bounded run: the focus chain and the visible window first (the engine's priority
    /// classes), at most [`BATCH_BUDGET`] of work (ADR-0022: the writer's interactive messages
    /// never wait for a whole page to fuse). What is left stays dirty for [`FuseStage::step`].
    fn run(&mut self) -> Vec<SrcNodeId> {
        let now_ms = self.facts.engine.now_ms();
        if now_ms > self.ivm.clock() {
            let rep = self.ivm.apply([Input::Tick(now_ms)]);
            self.stats.errors += rep.errors.len() as u64;
        }
        let runtime_published = self.pump_facts();
        let rep = self.ivm.run(Budget::until(Instant::now() + BATCH_BUDGET));
        self.stats.fusions += rep.fuse_calls as u64;
        let mut out: Vec<SrcNodeId> = runtime_published
            .into_iter()
            .filter_map(|n| self.src_of.get(n.0 as usize).copied().flatten())
            .collect();
        let mut hidden_toggles: Vec<NodeIdx> = Vec::new();
        for p in &rep.published {
            let Some(entry) = p.entry.as_ref() else {
                continue;
            };
            let now_hidden = entry.sem.flags.contains(SemFlags::HIDDEN);
            let was_hidden = self.hidden_nodes.contains(&p.node);
            if now_hidden != was_hidden {
                if now_hidden {
                    self.hidden_nodes.insert(p.node);
                } else {
                    self.hidden_nodes.remove(&p.node);
                }
                hidden_toggles.push(p.node);
            }
        }
        out.extend(
            rep.published
                .iter()
                .filter(|p| p.entry.is_some())
                .filter_map(|p| self.src_of.get(p.node.0 as usize).copied().flatten()),
        );
        // A hide toggle changes the effective hidden flag of the node and its whole subtree;
        // a parent move can change it for existing descendants. The translator re-patches them.
        let mut hidden_srcs: Vec<SrcNodeId> = Vec::new();
        for n in hidden_toggles {
            self.collect_subtree_srcs(n, &mut hidden_srcs);
        }
        hidden_srcs.extend(std::mem::take(&mut self.hidden_changed));
        out.extend(hidden_srcs);
        // Nodes whose input policy changed or ended: the mirror re-reads it (ADR-0032).
        out.append(&mut self.policy_retired);
        // Nodes whose list extent claim changed or ended (ADR-0030 RL-2).
        out.append(&mut self.extent_retired);
        // Nodes whose virtual actions changed or ended (ADR-0028).
        out.append(&mut self.vact_retired);
        // Declared parents whose virtual containers may have changed or ended (ADR-0029).
        out.append(&mut self.structure_retired);
        let (policy_dirty, extent_dirty, vact_dirty, structure_dirty) = match self.bridge() {
            Some(b) => (
                b.take_policy_dirty(),
                b.take_extent_dirty(),
                b.take_vact_dirty(),
                b.take_structure_dirty(),
            ),
            None => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
        };
        for dirty in [policy_dirty, extent_dirty, vact_dirty, structure_dirty] {
            out.extend(
                dirty
                    .into_iter()
                    .filter_map(|n| self.src_of.get(n as usize).copied().flatten()),
            );
        }
        out
    }
}

impl SemLookup for FuseStage {
    fn sem(&self, src: SrcNodeId) -> Option<Arc<SemEntry>> {
        let n = self.ids.get(&src)?;
        // PV-1: a node waiting for its fusion still has an entry (provisional, replaced by the
        // first real fusion), so no reader needs a branch for "not fused yet".
        self.ivm.entry_or_provisional(*n)
    }

    fn hidden(&self, src: SrcNodeId) -> bool {
        let Some(n) = self.ids.get(&src) else {
            return false;
        };
        self.effective_hidden_idx(*n)
    }

    fn policy(&self, src: SrcNodeId) -> Option<Arc<gorca_model::NodePolicy>> {
        let n = self.ids.get(&src)?;
        self.plugins.as_ref()?.open.as_ref()?.0.policy_of(n.0)
    }

    fn has_policies(&self) -> bool {
        self.plugins
            .as_ref()
            .and_then(|p| p.open.as_ref())
            .is_some_and(|(b, _)| b.has_policies())
    }

    fn extent(&self, src: SrcNodeId) -> Option<Arc<gorca_model::NodeExtent>> {
        let n = self.ids.get(&src)?;
        self.plugins.as_ref()?.open.as_ref()?.0.extent_of(n.0)
    }

    fn has_extents(&self) -> bool {
        self.plugins
            .as_ref()
            .and_then(|p| p.open.as_ref())
            .is_some_and(|(b, _)| b.has_extents())
    }

    fn vacts(&self, src: SrcNodeId) -> Option<Arc<gorca_model::VActs>> {
        let n = self.ids.get(&src)?;
        let (b, _) = self.plugins.as_ref()?.open.as_ref()?;
        let tree = IvmTree(&self.ivm);
        let src_of = &self.src_of;
        let src_joined = &self.src_joined;
        let map = |idx: u32| src_of.get(idx as usize).copied().flatten().map(|s| s.0);
        let joined = |idx: u32| src_joined.get(idx as usize).copied().unwrap_or(false);
        b.vacts_resolved(n.0, &tree, &map, &joined)
    }

    fn has_vacts(&self) -> bool {
        self.plugins
            .as_ref()
            .and_then(|p| p.open.as_ref())
            .is_some_and(|(b, _)| b.has_vacts())
    }

    fn groups(&self, src: SrcNodeId) -> Vec<gorca_model::SynthPlan> {
        let Some(n) = self.ids.get(&src) else {
            return Vec::new();
        };
        let Some((b, _)) = self.plugins.as_ref().and_then(|p| p.open.as_ref()) else {
            return Vec::new();
        };
        let tree = IvmTree(&self.ivm);
        let src_of = &self.src_of;
        let map = |idx: u32| src_of.get(idx as usize).copied().flatten().map(|s| s.0);
        b.groups_for(n.0, &tree, &map)
    }

    fn structure_parents(&self) -> Vec<SrcNodeId> {
        let Some((b, _)) = self.plugins.as_ref().and_then(|p| p.open.as_ref()) else {
            return Vec::new();
        };
        b.structure_parents()
            .into_iter()
            .filter_map(|n| self.src_of.get(n as usize).copied().flatten())
            .collect()
    }

    fn has_structure(&self) -> bool {
        self.plugins
            .as_ref()
            .and_then(|p| p.open.as_ref())
            .is_some_and(|(b, _)| b.has_structure())
    }

    fn note_structure_limit(&self, count: u64) {
        if let Some((b, _)) = self.plugins.as_ref().and_then(|p| p.open.as_ref()) {
            b.note_structure_limit(count);
        }
    }
}

/// The register writes of a record: a known group holding its default is `Absent` (the engine
/// was asked and said nothing), anything else is a value; an unknown group writes nothing.
pub fn writes_of(rec: &SrcRecord) -> Vec<Write> {
    fn pick<T: Default + PartialEq>(v: T, g: Group, f: impl FnOnce(T) -> Val) -> Write {
        if v == T::default() {
            Write::Absent(g)
        } else {
            Write::Val(f(v))
        }
    }
    let s = &rec.sem;
    let mut out = Vec::with_capacity(gorca_model::sem::GROUP_COUNT);
    for &g in Group::ALL {
        if !rec.known.has(g) {
            continue;
        }
        out.push(match g {
            Group::Role => pick(s.role, g, Val::Role),
            Group::Name => match &rec.name {
                Some(n) if !n.is_empty() => Write::Val(Val::Name(Arc::clone(n))),
                _ => Write::Absent(g),
            },
            Group::Description => match s.description() {
                Some(d) if !d.is_empty() => Write::Val(Val::Description(Arc::from(d))),
                _ => Write::Absent(g),
            },
            Group::Check => pick(s.check, g, Val::Check),
            Group::Press => pick(s.press, g, Val::Press),
            Group::Expand => pick(s.expand, g, Val::Expand),
            Group::Select => pick(s.select, g, Val::Select),
            Group::Current => pick(s.current, g, Val::Current),
            Group::Invalid => pick(s.invalid, g, Val::Invalid),
            Group::Popup => pick(s.popup, g, Val::Popup),
            Group::Avail => pick(s.avail, g, Val::Avail),
            Group::Flags => pick(s.flags, g, Val::Flags),
            Group::Level => pick(s.level, g, Val::Level),
            Group::SetPos => s
                .pos
                .map_or(Write::Absent(g), |p| Write::Val(Val::SetPos(p))),
            Group::Grid => s
                .grid
                .map_or(Write::Absent(g), |p| Write::Val(Val::Grid(p))),
            Group::Live => s
                .live
                .map_or(Write::Absent(g), |l| Write::Val(Val::Live(Some(l)))),
            Group::Orientation => pick(s.orientation, g, Val::Orientation),
            Group::Sort => pick(s.sort, g, Val::Sort),
            Group::RoleDescription
            | Group::Placeholder
            | Group::KeyShortcuts
            | Group::ValueText
            | Group::ErrorText
            | Group::NameFrom => gorca_fuse::rare_write(s, g).unwrap_or(Write::Absent(g)),
            Group::ContentDescriptionAnnotation | Group::ContentImageAltAnnotation => {
                Write::Absent(g)
            }
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use gorca_model::sem::{Check, GroupMask};
    use gorca_model::{AttrMap, Role, StateSet};

    use super::*;

    fn setup() -> FuseSetup {
        use gorca_fuse::{Profile, Rules};
        let mut profile = Profile::new(&[PrimarySlot::P0, PrimarySlot::P1], Rules::aria());
        profile.default_role = SemRole::Generic;
        FuseSetup {
            name: Arc::from("test"),
            profile,
            quirks: QuirkSet::default(),
        }
    }

    fn rec(role: SemRole, name: Option<&str>) -> Arc<SrcRecord> {
        let mut r = SrcRecord::default();
        r.sem.role = role;
        r.name = name.map(Arc::from);
        r.known = GroupMask::EMPTY;
        r.known.set(Group::Role, true);
        r.known.set(Group::Name, true);
        Arc::new(r)
    }

    fn node(id: u64, role: SemRole, name: Option<&str>) -> SrcNode {
        SrcNode {
            id: SrcNodeId(id),
            role: Role::Unknown,
            states: StateSet::default(),
            name: name.map(Arc::from),
            text: None,
            attrs: AttrMap::default(),
            local: None,
            rec: Some(rec(role, name)),
            synth_role: gorca_model::testing::sem_role(Role::Unknown),
        }
    }

    fn kids(p: u64, c: &[u64]) -> DocDelta {
        DocDelta::Children {
            parent: SrcNodeId(p),
            children: c.iter().map(|x| SrcNodeId(*x)).collect(),
        }
    }

    fn name_of(s: &FuseStage, id: u64) -> Option<String> {
        s.sem(SrcNodeId(id))
            .and_then(|e| e.name.as_deref().map(str::to_owned))
    }

    fn reset(root: u64) -> DocDelta {
        DocDelta::Reset {
            root: SrcNodeId(root),
            nav_id: 1,
        }
    }

    #[test]
    fn a_document_is_fused_and_content_names_flow_up() {
        let mut s = FuseStage::new(setup());
        let changed = s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                node(2, SemRole::Link, None),
                node(3, SemRole::StaticText, Some("Home")),
            ]),
            kids(1, &[2]),
            kids(2, &[3]),
        ]);
        assert!(changed.contains(&SrcNodeId(2)));
        // The link has no name of its own: it is named from its content.
        assert_eq!(name_of(&s, 2).as_deref(), Some("Home"));
        assert_eq!(s.sem(SrcNodeId(2)).map(|e| e.sem.role), Some(SemRole::Link));
        assert_eq!(s.len(), 3);
    }

    fn with_id(mut n: SrcNode, id: Option<&str>) -> SrcNode {
        let mut r = n.rec.as_deref().cloned().unwrap_or_default();
        r.dom_id = id.map(Arc::from);
        n.rec = Some(Arc::new(r));
        n
    }

    fn dom_id_of(s: &FuseStage, id: u64) -> Option<String> {
        s.sem(SrcNodeId(id))
            .and_then(|e| e.sem.dom_id().map(ToString::to_string))
    }

    #[test]
    fn the_html_id_of_a_record_reaches_the_entry_and_only_a_whole_node_record_clears_it() {
        let mut s = FuseStage::new(setup());
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                with_id(node(2, SemRole::Paragraph, None), Some("msg-1")),
            ]),
            kids(1, &[2]),
        ]);
        assert_eq!(dom_id_of(&s, 2).as_deref(), Some("msg-1"));
        assert_eq!(dom_id_of(&s, 1), None);
        // A focus fetch never carries the id; it must not clear what the source reported.
        let fetched = rec(SemRole::Paragraph, Some("Hello"));
        s.fact(SrcNodeId(2), &fetched, 5);
        assert_eq!(dom_id_of(&s, 2).as_deref(), Some("msg-1"));
        // The source's next record of the node is the whole attribute list: no id, none.
        s.apply(&[DocDelta::Upsert(vec![node(2, SemRole::Paragraph, None)])]);
        assert_eq!(dom_id_of(&s, 2), None);
    }

    #[test]
    fn a_later_batch_changes_only_what_it_touches_and_equal_input_changes_nothing() {
        let mut s = FuseStage::new(setup());
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                node(2, SemRole::Button, Some("Save")),
            ]),
            kids(1, &[2]),
        ]);
        let again = s.apply(&[DocDelta::Upsert(vec![node(
            2,
            SemRole::Button,
            Some("Save"),
        )])]);
        assert!(again.is_empty(), "an equal record is cut off: {again:?}");
        let ch = s.apply(&[DocDelta::Upsert(vec![node(
            2,
            SemRole::Button,
            Some("Store"),
        )])]);
        assert_eq!(ch, vec![SrcNodeId(2)]);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Store"));
    }

    #[test]
    fn child_lists_reorder_move_and_reap_like_the_translator() {
        let mut s = FuseStage::new(setup());
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                node(2, SemRole::Group, None),
                node(3, SemRole::Group, None),
                node(4, SemRole::StaticText, Some("a")),
                node(5, SemRole::StaticText, Some("b")),
            ]),
            kids(1, &[2, 3]),
            kids(2, &[4, 5]),
        ]);
        assert_eq!(s.len(), 5);
        // Move 5 under 3 and drop 4 from the tree: 4 is gone, 5 follows its new parent.
        s.apply(&[kids(2, &[]), kids(3, &[5])]);
        assert_eq!(s.len(), 4, "node 4 was dropped from every list and reaped");
        assert!(s.sem(SrcNodeId(4)).is_none());
        assert!(s.sem(SrcNodeId(5)).is_some());
        // An explicit removal takes a subtree nothing kept; one a list kept stays.
        s.apply(&[
            DocDelta::Removed(vec![SrcNodeId(3), SrcNodeId(1)]),
            kids(1, &[2, 3]),
        ]);
        assert_eq!(
            s.len(),
            4,
            "3 stayed (a list kept it), the root is never removed"
        );
        s.apply(&[kids(1, &[2]), DocDelta::Removed(vec![SrcNodeId(3)])]);
        assert_eq!(s.len(), 2, "3 and its child 5 left");
        // Slots are reused.
        let slots = s.src_of.len();
        s.apply(&[
            DocDelta::Upsert(vec![node(9, SemRole::Button, Some("x"))]),
            kids(1, &[2, 9]),
        ]);
        assert_eq!(s.src_of.len(), slots, "a freed engine slot was reused");
    }

    #[test]
    fn a_listed_child_without_an_upsert_is_not_alive_until_it_arrives() {
        let mut s = FuseStage::new(setup());
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![node(1, SemRole::DocumentWeb, None)]),
            kids(1, &[7]),
        ]);
        assert!(s.sem(SrcNodeId(7)).is_none(), "a placeholder has no entry");
        s.apply(&[DocDelta::Upsert(vec![node(
            7,
            SemRole::Button,
            Some("Late"),
        )])]);
        assert_eq!(name_of(&s, 7).as_deref(), Some("Late"));
    }

    #[test]
    fn a_reset_starts_a_new_document_and_hostile_lists_only_count_errors() {
        let mut s = FuseStage::new(setup());
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![node(1, SemRole::DocumentWeb, None)]),
            kids(1, &[2]),
        ]);
        s.apply(&[
            reset(10),
            DocDelta::Upsert(vec![node(10, SemRole::DocumentWeb, None)]),
        ]);
        assert_eq!(s.len(), 1, "the old page is gone");
        assert!(s.sem(SrcNodeId(2)).is_none());
        // A cycle (a node listing its ancestor) is refused and counted, nothing panics.
        s.apply(&[
            DocDelta::Upsert(vec![node(11, SemRole::Group, None)]),
            kids(10, &[11]),
            kids(11, &[10]),
        ]);
        assert!(s.stats().errors >= 1);
        assert_eq!(
            s.sem(SrcNodeId(10)).map(|e| e.sem.role),
            Some(SemRole::DocumentWeb)
        );
    }

    #[test]
    fn a_fact_is_older_than_the_next_batch_and_newer_than_the_last() {
        let mut s = FuseStage::new(setup());
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                node(2, SemRole::Button, Some("Old")),
            ]),
            kids(1, &[2]),
        ]);
        let t = s.timeline();
        // Issued after batch t: wins over it.
        let ch = s.fact(SrcNodeId(2), &rec(SemRole::Button, Some("Fresh")), t);
        assert_eq!(ch, Some(vec![SrcNodeId(2)]));
        assert_eq!(name_of(&s, 2).as_deref(), Some("Fresh"));
        // A fact issued before the batch that followed it loses to that batch.
        s.apply(&[DocDelta::Upsert(vec![node(
            2,
            SemRole::Button,
            Some("Batch"),
        )])]);
        let late = s.fact(SrcNodeId(2), &rec(SemRole::Button, Some("Stale")), t);
        assert_eq!(late, Some(Vec::new()), "older than the batch: no change");
        assert_eq!(name_of(&s, 2).as_deref(), Some("Batch"));
        // Unknown node: no entry to write.
        assert!(
            s.fact(SrcNodeId(99), &rec(SemRole::Button, None), t)
                .is_none()
        );
    }

    #[test]
    fn writes_are_absent_for_defaults_and_nothing_for_unknown_groups() {
        let mut r = SrcRecord::default();
        r.sem.role = SemRole::Checkbox;
        r.sem.check = Check::On;
        r.known.set(Group::Role, true);
        r.known.set(Group::Check, true);
        r.known.set(Group::Expand, true);
        let w = writes_of(&r);
        assert_eq!(w.len(), 3, "unknown groups write nothing: {w:?}");
        assert!(w.contains(&Write::Val(Val::Check(Check::On))));
        assert!(w.contains(&Write::Absent(Group::Expand)));
    }

    /// A first block of a big page is fused inside the flush that publishes it: the cost per node
    /// is part of the first-useful latency. The bound is loose (debug build, shared host); the
    /// printed number is the measurement.
    #[test]
    fn a_big_first_block_fuses_in_bounded_time() {
        const N: u64 = 20_000;
        let mut nodes = vec![node(1, SemRole::DocumentWeb, None)];
        let mut lists: Vec<DocDelta> = Vec::new();
        let mut top: Vec<u64> = Vec::new();
        for g in 0..(N / 20) {
            let gid = 2 + g * 21;
            nodes.push(node(gid, SemRole::Group, None));
            let mut ks = Vec::new();
            for i in 1..=20 {
                nodes.push(node(gid + i, SemRole::Link, Some("link")));
                ks.push(gid + i);
            }
            lists.push(kids(gid, &ks));
            top.push(gid);
        }
        lists.push(kids(1, &top));
        let mut batch = vec![reset(1), DocDelta::Upsert(nodes)];
        batch.extend(lists);
        let mut s = FuseStage::new(setup());
        let t = std::time::Instant::now();
        let mut changed = s.apply(&batch);
        let first = t.elapsed();
        while s.pending() > 0 {
            changed.extend(s.step());
        }
        let took = t.elapsed();
        eprintln!("first run {first:?}");
        assert!(
            first < Duration::from_millis(500),
            "the first run is bounded: {first:?}"
        );
        eprintln!(
            "fuse stage: {} nodes in {:?} ({:.2} us/node, debug build)",
            s.len(),
            took,
            took.as_secs_f64() * 1e6 / f64::from(u32::try_from(s.len()).unwrap_or(u32::MAX))
        );
        assert!(changed.len() >= usize::try_from(N).unwrap());
        assert!(took < std::time::Duration::from_secs(20), "{took:?}");
    }

    /// C3b: the label inferred from the layout is an S4 fact: it fills a nameless control, is
    /// hedged and tainted, never replaces a name a primary gave, and shows up in the entry.
    #[test]
    fn an_inferred_label_is_the_lowest_trust_name() {
        use gorca_model::sem::{ConfClass, ProvCode, TrustTier};
        let mut s = FuseStage::new(setup());
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                node(2, SemRole::TextBox, None),
                node(3, SemRole::TextBox, Some("Email")),
            ]),
            kids(1, &[2, 3]),
        ]);
        assert_eq!(name_of(&s, 2), None, "nothing named it");
        let changed = s
            .infer_label(SrcNodeId(2), "First name")
            .expect("a node of the engine");
        assert!(changed.contains(&SrcNodeId(2)));
        assert_eq!(name_of(&s, 2).as_deref(), Some("First name"));
        let e = s.sem(SrcNodeId(2)).expect("entry");
        assert_eq!(e.prov.get(Group::Name), Some(ProvCode::Inferred));
        assert_ne!(
            ConfClass::from_code(e.hedge.get(Group::Name)),
            Some(ConfClass::Asserted),
            "hedged"
        );
        assert_eq!(
            TrustTier::from_code(e.taint.get(Group::Name)),
            Some(TrustTier::T3Untrusted)
        );
        // A primary name wins: the label is shadowed.
        s.infer_label(SrcNodeId(3), "Other");
        assert_eq!(name_of(&s, 3).as_deref(), Some("Email"));
        // A node the engine does not know is refused, not invented.
        assert!(s.infer_label(SrcNodeId(99), "x").is_none());
        // The primary's name arriving later supersedes the guess.
        s.apply(&[DocDelta::Upsert(vec![node(
            2,
            SemRole::TextBox,
            Some("Given name"),
        )])]);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Given name"));
    }

    /// M-3 storm bench (C3 review, pre-M22b): a streaming leaf renamed in three tree shapes, the
    /// fusion stage end to end (apply, run to quiescence). The counts are exact and asserted; the
    /// times are printed (`--nocapture`, use `--release` for the recorded numbers) and bounded
    /// loosely so a debug build passes.
    mod storm {
        use super::*;

        struct Tree {
            nodes: Vec<SrcNode>,
            kids: Vec<DocDelta>,
            leaf: u64,
        }

        fn leaf_node(id: u64, text: &str) -> SrcNode {
            node(id, SemRole::StaticText, Some(text))
        }

        /// 500 list items with a paragraph and 20 leaves each in the last; the last leaf streams.
        fn chat_log() -> Tree {
            let mut nodes = vec![
                node(1, SemRole::DocumentWeb, None),
                node(2, SemRole::List, None),
            ];
            let mut kids = vec![kids(1, &[2])];
            let mut items = Vec::new();
            let mut next = 10;
            let mut leaf = 0;
            for i in 0..500u64 {
                let item = next;
                next += 1;
                nodes.push(node(item, SemRole::ListItem, None));
                items.push(item);
                let wrapper = next;
                next += 1;
                nodes.push(node(wrapper, SemRole::Generic, None));
                let para = next;
                next += 1;
                nodes.push(node(para, SemRole::Paragraph, None));
                let n_leaves = if i == 499 { 20 } else { 1 };
                let mut ls = Vec::new();
                for _ in 0..n_leaves {
                    leaf = next;
                    next += 1;
                    nodes.push(leaf_node(leaf, "word"));
                    ls.push(leaf);
                }
                kids.push(self::kids(item, &[wrapper]));
                kids.push(self::kids(wrapper, &[para]));
                kids.push(self::kids(para, &ls));
            }
            kids.push(self::kids(2, &items));
            Tree { nodes, kids, leaf }
        }

        /// One list item over 8 nameless levels with fan-out 2: 256 leaves.
        fn deep_item() -> Tree {
            let mut nodes = vec![
                node(1, SemRole::DocumentWeb, None),
                node(2, SemRole::ListItem, None),
            ];
            let mut kids = vec![kids(1, &[2])];
            let mut level = vec![2u64];
            let mut next = 10;
            let mut leaf = 0;
            for depth in 0..8 {
                let mut below = Vec::new();
                for p in &level {
                    let a = next;
                    let b = next + 1;
                    next += 2;
                    let role = if depth == 7 {
                        SemRole::StaticText
                    } else {
                        SemRole::Generic
                    };
                    let name = (depth == 7).then_some("t");
                    nodes.push(node(a, role, name));
                    nodes.push(node(b, role, name));
                    kids.push(self::kids(*p, &[a, b]));
                    below.extend([a, b]);
                    leaf = b;
                }
                level = below;
            }
            Tree { nodes, kids, leaf }
        }

        /// 64 list items nested through nameless lists.
        fn nested_items() -> Tree {
            let mut nodes = vec![node(1, SemRole::DocumentWeb, None)];
            let mut kids = Vec::new();
            let mut parent = 1;
            let mut next = 10;
            for _ in 0..64 {
                let list = next;
                let item = next + 1;
                next += 2;
                nodes.push(node(list, SemRole::List, None));
                nodes.push(node(item, SemRole::ListItem, None));
                kids.push(self::kids(parent, &[list]));
                kids.push(self::kids(list, &[item]));
                parent = item;
            }
            let leaf = next;
            nodes.push(leaf_node(leaf, "tok"));
            kids.push(self::kids(parent, &[leaf]));
            Tree { nodes, kids, leaf }
        }

        fn settle(s: &mut FuseStage) {
            let mut guard = 0;
            while s.pending() > 0 && guard < 1_000 {
                s.step();
                guard += 1;
            }
        }

        /// (fusions per rename, mean time per rename) over `n` renames of the tree's leaf.
        fn measure(t: Tree, n: u32) -> (f64, std::time::Duration) {
            let mut s = FuseStage::new(setup());
            let mut batch = vec![reset(1), DocDelta::Upsert(t.nodes)];
            batch.extend(t.kids);
            s.apply(&batch);
            settle(&mut s);
            let before = s.stats().fusions;
            let start = std::time::Instant::now();
            for i in 0..n {
                let text = format!("tok{i}");
                s.apply(&[DocDelta::Upsert(vec![leaf_node(t.leaf, &text)])]);
                settle(&mut s);
            }
            let dt = start.elapsed() / n;
            let delta = u32::try_from(s.stats().fusions - before).unwrap_or(u32::MAX);
            let per = f64::from(delta) / f64::from(n);
            assert_eq!(s.stats().errors, 0);
            (per, dt)
        }

        #[test]
        fn a_streaming_leaf_costs_a_bounded_number_of_fusions() {
            let (chat, t_chat) = measure(chat_log(), 200);
            let (deep, t_deep) = measure(deep_item(), 200);
            let (nested, t_nested) = measure(nested_items(), 200);
            eprintln!("M-3 chat log     : {chat:.1} fusions/rename, {t_chat:?}/rename");
            eprintln!("M-3 deep item    : {deep:.1} fusions/rename, {t_deep:?}/rename");
            eprintln!("M-3 nested items : {nested:.1} fusions/rename, {t_nested:?}/rename");
            // The counts (2.0, 2.0, 65: one fusion per reader whose name really changes; was 3.0, 3.0, 130): a regression that widens the cascade fails.
            assert!(chat <= 3.0, "{chat}");
            assert!(deep <= 3.0, "{deep}");
            assert!(nested <= 70.0, "{nested}");
            // 10k events/s is 100 us per event; debug builds get a wider allowance.
            let limit =
                std::time::Duration::from_millis(if cfg!(debug_assertions) { 20 } else { 2 });
            assert!(t_chat < limit && t_deep < limit && t_nested < limit);
        }
    }

    // ---- plugins (M18a) -----------------------------------------------------------------

    use crate::doc_actor::translate::Translator;
    use crate::plugin_port::PluginTier;
    use crate::plugin_port::testing::{svc, svc_full, svc_hide, svc_with};

    fn with_class(mut n: SrcNode, class: &str) -> SrcNode {
        let mut r = n.rec.as_deref().cloned().unwrap_or_default();
        r.class = Some(Arc::from(class));
        n.rec = Some(Arc::new(r));
        n
    }

    fn hint(url: &str) -> DocDelta {
        DocDelta::Hint(DocHint::RouteChanged {
            url: Arc::from(url),
            nav_id: 1,
        })
    }

    fn chat_doc(child_text: &str) -> Vec<DocDelta> {
        vec![
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                with_class(node(2, SemRole::Button, Some("AL Alice 15:00")), "watch"),
                node(3, SemRole::StaticText, Some(child_text)),
            ]),
            kids(1, &[2]),
            kids(2, &[3]),
        ]
    }

    #[test]
    fn a_plugin_patch_is_in_the_first_published_entry_and_follows_a_real_change_only() {
        let (service, jobs) = svc(false);
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        let mut batch = vec![reset(1)];
        batch.extend(chat_doc("Alice"));
        s.apply(&batch);
        // S1 beat the observed name, in the same publish as the observation.
        assert_eq!(name_of(&s, 2).as_deref(), Some("Alice!"));
        assert_eq!(*jobs.lock().unwrap(), 1);
        // Unrelated churn does not call the plugin again (PF-4).
        s.apply(&[DocDelta::Upsert(vec![node(1, SemRole::DocumentWeb, None)])]);
        assert_eq!(*jobs.lock().unwrap(), 1);
        // The child the call read changed: one more call, new value.
        s.apply(&[DocDelta::Upsert(vec![node(
            3,
            SemRole::StaticText,
            Some("Bob"),
        )])]);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Bob!"));
        assert_eq!(*jobs.lock().unwrap(), 2);
        // The same row again is not a change.
        s.apply(&[DocDelta::Upsert(vec![node(
            3,
            SemRole::StaticText,
            Some("Bob"),
        )])]);
        assert_eq!(*jobs.lock().unwrap(), 2);
    }

    /// A plugin `facts.hide` withholds its target and every observed descendant from the fused
    /// model and the mirror (hidden flags), including descendants added later, and `unhide`
    /// restores them.
    #[test]
    fn a_plugin_hide_withholds_the_subtree_until_unhidden() {
        use crate::browse::present::{Item, describe};
        use gorca_doc::web::{DocRead, NodeFlags, channel};

        let hide = Arc::new(std::sync::Mutex::new(Some(true)));
        let (service, _jobs, _probe) = svc_hide(PluginTier::FirstParty, Arc::clone(&hide));
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        let text_node = |id: u64, t: &str| {
            let mut n = SrcNode {
                text: Some(Arc::from(t)),
                ..node(id, SemRole::StaticText, Some(t))
            };
            n.states = StateSet::VISIBLE | StateSet::SHOWING;
            n
        };
        let mut host = with_class(node(2, SemRole::Button, Some("Observed label")), "watch");
        host.states = StateSet::VISIBLE | StateSet::SHOWING;
        let mut root = node(1, SemRole::DocumentWeb, None);
        root.states = StateSet::VISIBLE | StateSet::SHOWING;
        let batch = vec![
            reset(1),
            DocDelta::Upsert(vec![root, host, text_node(3, "Alice")]),
            kids(1, &[2]),
            kids(2, &[3]),
            DocDelta::Settled { batch: 1 },
        ];
        let changed = s.apply(&batch);
        // The plugin's own name still applied; existence is hidden on the host and the child.
        assert_eq!(name_of(&s, 2).as_deref(), Some("Alice!"));
        assert!(s.hidden(SrcNodeId(2)));
        assert!(s.hidden(SrcNodeId(3)));
        assert!(changed.contains(&SrcNodeId(2)), "{changed:?}");
        assert!(changed.contains(&SrcNodeId(3)), "{changed:?}");
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        t.apply_fused(&mut w, batch, &s, &changed).unwrap();
        w.publish();
        let hidden_in_doc = |t: &Translator, r: &DocRead, src: u64| -> Option<bool> {
            let id = t.id_of(SrcNodeId(src))?;
            r.with(|d| d.node(id).map(|v| v.flags.contains(NodeFlags::HIDDEN)))
        };
        let said = |items: Vec<Item>| {
            items
                .iter()
                .flat_map(|i| i.text().split_whitespace())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(hidden_in_doc(&t, &r, 2), Some(true));
        assert_eq!(hidden_in_doc(&t, &r, 3), Some(true));
        let line = r.with(|d| said(describe(d, 0, d.text_len())));
        assert!(
            !line.contains("Alice"),
            "hidden row is not browsable: {line}"
        );

        // A descendant added under the hidden host is hidden too, even though its own observed
        // entry carries no flag.
        let append = vec![
            DocDelta::Upsert(vec![text_node(4, "later")]),
            kids(2, &[3, 4]),
            DocDelta::Settled { batch: 2 },
        ];
        let appended = s.apply(&append);
        assert!(s.hidden(SrcNodeId(4)));
        assert!(appended.contains(&SrcNodeId(4)), "{appended:?}");
        t.apply_fused(&mut w, append, &s, &appended).unwrap();
        w.publish();
        assert_eq!(hidden_in_doc(&t, &r, 4), Some(true));

        // Unhide: a real change makes the plugin answer again; the host and both children lose
        // the hidden flag and the browse line is back.
        *hide.lock().unwrap() = Some(false);
        let batch3 = vec![
            DocDelta::Upsert(vec![text_node(3, "Bob")]),
            DocDelta::Settled { batch: 3 },
        ];
        let changed3 = s.apply(&batch3);
        assert!(!s.hidden(SrcNodeId(2)));
        assert!(!s.hidden(SrcNodeId(3)));
        assert!(!s.hidden(SrcNodeId(4)));
        assert!(changed3.contains(&SrcNodeId(2)), "{changed3:?}");
        assert!(changed3.contains(&SrcNodeId(3)), "{changed3:?}");
        assert!(changed3.contains(&SrcNodeId(4)), "{changed3:?}");
        t.apply_fused(&mut w, batch3, &s, &changed3).unwrap();
        w.publish();
        assert_eq!(hidden_in_doc(&t, &r, 2), Some(false));
        assert_eq!(hidden_in_doc(&t, &r, 3), Some(false));
        assert_eq!(hidden_in_doc(&t, &r, 4), Some(false));
        let line = r.with(|d| said(describe(d, 0, d.text_len())));
        assert!(
            line.contains("Boblater!"),
            "unhidden row is browsable: {line}"
        );
    }

    /// A stage over a plugin with `[[input]]` rows: the policy is part of what the translator reads
    /// for the node, follows the row, and ends with the scope (ADR-0032 IP-I6).
    #[test]
    fn input_policy_rows_reach_the_stage_follow_the_node_and_end_with_the_scope() {
        use crate::plugin_port::testing::svc_inputs;
        use crate::plugin_port::{InputDecl, InputOn};
        use gorca_model::ItemFocus;
        let rows = vec![
            InputDecl {
                on: InputOn::Watch(1),
                items: ItemFocus::Browse,
                pass: None,
            },
            InputDecl {
                on: InputOn::Page,
                items: ItemFocus::Core,
                pass: None,
            },
        ];
        let service = svc_inputs(PluginTier::TrustedThirdParty, rows);
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        let mut batch = vec![reset(1)];
        batch.extend(chat_doc("Alice"));
        let changed = s.apply(&batch);
        let items = |s: &FuseStage, id: u64| s.policy(SrcNodeId(id)).map(|p| p.items);
        assert_eq!(items(&s, 2), Some(ItemFocus::Browse), "the watched node");
        assert_eq!(items(&s, 1), Some(ItemFocus::Core), "the page root");
        assert_eq!(items(&s, 3), None, "an unrelated node");
        assert!(s.has_policies());
        assert!(
            changed.contains(&SrcNodeId(1)) && changed.contains(&SrcNodeId(2)),
            "the translator is told which nodes carry a new policy: {changed:?}"
        );
        // The node stops matching: the policy goes and the node is reported once.
        let changed = s.apply(&[DocDelta::Upsert(vec![node(
            2,
            SemRole::Button,
            Some("AL Alice 15:00"),
        )])]);
        assert_eq!(items(&s, 2), None);
        assert!(changed.contains(&SrcNodeId(2)), "{changed:?}");
        // The scope closes (the document left its origin): every policy ends, and the nodes that
        // carried one are reported so the mirror drops it.
        s.close_scope();
        assert!(!s.has_policies());
        assert_eq!(items(&s, 1), None);
        let changed = s.step();
        assert!(changed.contains(&SrcNodeId(1)), "{changed:?}");
    }

    #[test]
    fn a_scope_that_needs_a_url_stays_closed_until_the_document_reports_one() {
        let (service, jobs) = svc(true);
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        let mut batch = vec![reset(1)];
        batch.extend(chat_doc("Alice"));
        s.apply(&batch);
        assert_eq!(name_of(&s, 2).as_deref(), Some("AL Alice 15:00"));
        assert_eq!(*jobs.lock().unwrap(), 0);
        // A new document with a URL opens it.
        let mut batch = vec![reset(1), hint("https://web.telegram.org/a/")];
        batch.extend(chat_doc("Alice"));
        s.apply(&batch);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Alice!"));
    }

    /// ADR-0022: a name a plugin fact gave a button is the name every presentation path reads,
    /// not the observed one: the mirror's name, the browse line and quick navigation. A button
    /// with no name of its own and a button with a name and text are both covered.
    #[test]
    fn a_plugin_name_reaches_the_browse_line_and_quick_navigation() {
        use crate::browse::present::{Item, describe, describe_node};
        use gorca_doc::web::channel;

        let text_node = |id: u64, t: &str| SrcNode {
            text: Some(Arc::from(t)),
            ..node(id, SemRole::StaticText, Some(t))
        };
        let (service, _jobs) = svc(false);
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        let batch = vec![
            reset(1),
            DocDelta::Upsert(
                vec![
                    node(1, SemRole::DocumentWeb, None),
                    with_class(node(2, SemRole::Button, None), "watch"),
                    text_node(3, "Alice"),
                    with_class(node(4, SemRole::Button, Some("Observed label")), "watch"),
                    text_node(5, "Bob"),
                ]
                .into_iter()
                .map(|mut n| {
                    n.states = StateSet::VISIBLE | StateSet::SHOWING;
                    n
                })
                .collect(),
            ),
            kids(1, &[2, 4]),
            kids(2, &[3]),
            kids(4, &[5]),
            DocDelta::Settled { batch: 1 },
        ];
        s.apply(&batch);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Alice!"));
        assert_eq!(name_of(&s, 4).as_deref(), Some("Bob!"));
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        t.apply_fused(&mut w, batch, &s, &[]).unwrap();
        w.publish();
        r.with(|d| {
            // The mirror's own name field is the fused one.
            let names: Vec<Option<String>> = d
                .preorder()
                .filter_map(|id| d.node(id))
                .filter(|v| v.role == SemRole::Button)
                .map(|v| v.name.map(str::to_owned))
                .collect();
            assert_eq!(
                names,
                vec![Some("Alice!".to_owned()), Some("Bob!".to_owned())]
            );
            // The source's own name stays on the node for the armed-click check.
            let observed: Vec<Option<String>> = d
                .preorder()
                .filter_map(|id| d.node(id))
                .filter(|v| v.role == SemRole::Button)
                .map(|v| {
                    v.data
                        .and_then(|m| m.observed_name.as_deref().map(str::to_owned))
                })
                .collect();
            assert_eq!(observed, vec![None, Some("Observed label".to_owned())]);
            let said = |items: Vec<Item>| {
                items
                    .iter()
                    .flat_map(|i| i.text().split_whitespace())
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let line = said(describe(d, 0, d.text_len()));
            assert!(line.contains("Alice!") && line.contains("Bob!"), "{line}");
            assert!(!line.contains("unlabeled"), "{line}");
            assert!(!line.contains("Observed label"), "{line}");
            for id in d.preorder() {
                if d.node(id).is_some_and(|v| v.role == SemRole::Button) {
                    let q = said(describe_node(d, id));
                    assert!(q.contains('!') && q.contains("button"), "{q}");
                }
            }
        });
    }

    #[test]
    fn a_removed_node_and_a_new_document_leave_no_patch_behind() {
        let (service, _) = svc(false);
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        let mut batch = vec![reset(1)];
        batch.extend(chat_doc("Alice"));
        s.apply(&batch);
        s.apply(&[DocDelta::Children {
            parent: SrcNodeId(1),
            children: smallvec::SmallVec::new(),
        }]);
        assert!(s.sem(SrcNodeId(2)).is_none());
        s.apply(&[
            reset(9),
            DocDelta::Upsert(vec![node(9, SemRole::DocumentWeb, None)]),
        ]);
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn a_url_that_arrives_after_the_first_block_activates_the_plugin_for_what_is_there() {
        let (service, jobs) = svc(true);
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        // The first block is published at once, without the URL: nothing is patched.
        let mut batch = vec![reset(1)];
        batch.extend(chat_doc("Alice"));
        s.apply(&batch);
        assert_eq!(name_of(&s, 2).as_deref(), Some("AL Alice 15:00"));
        assert_eq!(*jobs.lock().unwrap(), 0);
        // The hint comes as a batch of its own; the plugin then derives the nodes already in the
        // document and its facts are a refinement of the entry.
        let changed = s.apply(&[hint("https://web.telegram.org/a/")]);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Alice!"));
        assert!(changed.contains(&SrcNodeId(2)), "{changed:?}");
        assert_eq!(*jobs.lock().unwrap(), 1);
        // A removed node leaves nothing waiting for a scope that never opens.
        let (service, _) = svc(true);
        let mut s2 = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        s2.apply(&batch);
        s2.apply(&[DocDelta::Children {
            parent: SrcNodeId(1),
            children: smallvec::SmallVec::new(),
        }]);
        s2.apply(&[hint("https://web.telegram.org/a/")]);
        assert!(s2.sem(SrcNodeId(2)).is_none());
    }

    const HOME: &str = "http://127.0.0.1:8080/";

    /// ADR-0031 G-8: a navigation from a matching origin to another one in the same document
    /// actor, with the new page's first block published before its URL: no row of the new
    /// generation reaches the plugin, however the URL turns out.
    #[test]
    fn a_navigation_to_another_origin_delivers_no_row_of_the_new_generation() {
        let (service, jobs, probe) =
            svc_full(true, true, PluginTier::TrustedThirdParty, Some(HOME));
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        // Generation A matches.
        let mut a = vec![reset(1), hint("http://127.0.0.1:8080/a")];
        a.extend(chat_doc("Alice"));
        s.apply(&a);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Alice!"));
        assert_eq!(*jobs.lock().unwrap(), 1);
        let gen_a = probe.opened.lock().unwrap()[0].generation;
        // Navigation to B: B's first block comes first, its URL after.
        let mut b = vec![reset(1)];
        b.extend(chat_doc("Mallory"));
        s.apply(&b);
        s.apply(&[hint("http://127.0.0.1:8081/")]);
        s.apply(&[hint("http://127.0.0.1.evil.test:8080/")]);
        assert_eq!(*jobs.lock().unwrap(), 1, "no job for generation B");
        assert_eq!(probe.opened.lock().unwrap().len(), 1, "no scope for B");
        for (gen_seen, _) in probe.rows.lock().unwrap().iter() {
            assert_eq!(
                *gen_seen, gen_a,
                "only generation A rows were ever delivered"
            );
        }
        assert_eq!(name_of(&s, 2).as_deref(), Some("AL Alice 15:00"));
        // A later navigation back to a matching origin opens a scope bound to its own generation.
        let mut c = vec![reset(1), hint("http://127.0.0.1:8080/c")];
        c.extend(chat_doc("Carol"));
        s.apply(&c);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Carol!"));
        let opened = probe.opened.lock().unwrap().clone();
        assert_eq!(opened.len(), 2);
        assert!(opened[1].generation > gen_a);
        for (gen_seen, _) in probe.rows.lock().unwrap().iter().skip(1) {
            assert_eq!(*gen_seen, opened[1].generation);
        }
    }

    /// SC-2 inside one document: a URL report of another origin closes the open scope at once,
    /// retracts its facts and keeps it closed until the next navigation.
    #[test]
    fn an_origin_change_without_a_reset_closes_the_scope_and_retracts_the_facts() {
        let (service, jobs, probe) =
            svc_full(true, true, PluginTier::TrustedThirdParty, Some(HOME));
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        let mut a = vec![reset(1), hint("http://127.0.0.1:8080/a")];
        a.extend(chat_doc("Alice"));
        s.apply(&a);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Alice!"));
        // Same origin, another path: the scope stays.
        s.apply(&[hint("http://127.0.0.1:8080/other")]);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Alice!"));
        // Another origin: closed, facts gone.
        s.apply(&[hint("http://evil.test/")]);
        assert_eq!(name_of(&s, 2).as_deref(), Some("AL Alice 15:00"));
        let before = *jobs.lock().unwrap();
        // New content, and a hint back to the first origin: nothing runs again in this document.
        s.apply(&[
            DocDelta::Upsert(vec![node(3, SemRole::StaticText, Some("Changed"))]),
            hint("http://127.0.0.1:8080/a"),
        ]);
        assert_eq!(*jobs.lock().unwrap(), before);
        assert_eq!(probe.opened.lock().unwrap().len(), 1);
        assert_eq!(name_of(&s, 2).as_deref(), Some("AL Alice 15:00"));
    }

    fn frame_doc() -> Vec<DocDelta> {
        // root 1 -> [2 watched row, 4 iframe -> 5 nested document -> 6 watched row -> 7 text]
        vec![
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                with_class(node(2, SemRole::Button, Some("outer")), "watch"),
                node(3, SemRole::StaticText, Some("o")),
                node(4, SemRole::Iframe, None),
                node(5, SemRole::DocumentWeb, None),
                with_class(node(6, SemRole::Button, Some("inner")), "watch"),
                node(7, SemRole::StaticText, Some("i")),
            ]),
            kids(1, &[2, 4]),
            kids(2, &[3]),
            kids(4, &[5]),
            kids(5, &[6]),
            kids(6, &[7]),
        ]
    }

    /// ADR-0031 G-9 (fail-closed variant of SC-3): nested documents are opaque to a third party:
    /// absent from its snapshots, never watched, no fact on them; a first-party plugin still sees
    /// them. A node that moves under a frame later loses its facts.
    #[test]
    fn a_third_party_never_sees_across_a_frame_boundary() {
        for (tier, sees_inner) in [
            (PluginTier::TrustedThirdParty, false),
            (PluginTier::FirstParty, true),
        ] {
            let (service, _, probe) = svc_full(false, false, tier, None);
            let mut s =
                FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
            let mut batch = vec![reset(1)];
            batch.extend(frame_doc());
            s.apply(&batch);
            assert_eq!(name_of(&s, 2).as_deref(), Some("o!"), "outside the frame");
            assert_eq!(
                name_of(&s, 6).as_deref(),
                Some(if sees_inner { "i!" } else { "inner" }),
                "{tier:?}: inside the frame"
            );
            let widest = probe
                .rows
                .lock()
                .unwrap()
                .iter()
                .map(|(_, r)| r.len())
                .max()
                .unwrap_or(0);
            if sees_inner {
                assert!(widest >= 3);
            } else {
                // The outer row, its text and the root: nothing of the four frame nodes.
                assert!(
                    widest <= 3,
                    "snapshot of {widest} rows crossed the boundary"
                );
            }
        }
        // A watched row moved under an iframe after it was derived loses its facts.
        let (service, _, _) = svc_full(false, false, PluginTier::TrustedThirdParty, None);
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                with_class(node(6, SemRole::Button, Some("inner")), "watch"),
                node(7, SemRole::StaticText, Some("i")),
            ]),
            kids(1, &[6]),
            kids(6, &[7]),
        ]);
        assert_eq!(name_of(&s, 6).as_deref(), Some("i!"));
        s.apply(&[
            DocDelta::Upsert(vec![node(4, SemRole::Iframe, None)]),
            kids(1, &[4]),
            kids(4, &[6]),
        ]);
        assert_eq!(
            name_of(&s, 6).as_deref(),
            Some("inner"),
            "retracted behind the frame"
        );
    }

    #[derive(Debug)]
    struct StructSvc {
        enabled: Arc<std::sync::atomic::AtomicBool>,
    }

    struct StructRunner {
        metas: Vec<crate::plugin_port::PluginMeta>,
    }

    impl crate::plugin_port::ScopeRunner for StructRunner {
        fn plugins(&self) -> &[crate::plugin_port::PluginMeta] {
            &self.metas
        }
        fn watches(&self, _row: &Row) -> Vec<(usize, u16)> {
            Vec::new()
        }
        fn vgroup_decls(&self) -> Vec<Vec<crate::plugin_port::VGroupDecl>> {
            use crate::plugin_port::{VGroupDecl, VGroupOn};
            use gorca_model::VActOwner;
            use gorca_model::synth::{SpanSpec, SynthRole, VGroup, VGroupSpec};
            vec![vec![VGroupDecl {
                on: VGroupOn::Selector(1),
                spec: VGroupSpec {
                    owner: VActOwner {
                        id: Arc::from("p"),
                        name: Arc::from("P"),
                        first_party: true,
                        tainted: false,
                    },
                    group: VGroup {
                        id: 1,
                        role: SynthRole::Region,
                        name: Arc::from("Chat header"),
                        span: SpanSpec::Set(1),
                    },
                },
            }]]
        }
        fn vgroup_matches(&self, row: &Row) -> Vec<(usize, usize)> {
            (row.class.as_deref() == Some("layout"))
                .then_some(vec![(0, 0)])
                .unwrap_or_default()
        }
        fn vgroup_selectors(&self) -> Vec<Vec<gorca_model::VSelector>> {
            vec![vec![gorca_model::VSelector {
                owner: Arc::from("p"),
                id: 1,
                tag: None,
                class: Some(Arc::from("pane")),
                aria_role: None,
            }]]
        }
        fn interactive(
            &mut self,
            _t0_ns: u64,
            _wait: bool,
            _jobs: Vec<crate::plugin_port::Job>,
        ) -> crate::plugin_port::Handoff {
            crate::plugin_port::Handoff::default()
        }
        fn background(&mut self, _jobs: Vec<crate::plugin_port::Job>) {}
        fn poll(&mut self, _out: &mut Vec<crate::plugin_port::Reply>) {}
        fn outstanding(&self) -> bool {
            false
        }
    }

    impl crate::plugin_port::PluginService for StructSvc {
        fn wants_url(&self) -> bool {
            false
        }
        fn open(
            &self,
            _scope: &crate::plugin_port::ScopeSpec,
            _wake: Arc<dyn Fn() + Send + Sync>,
        ) -> Option<Box<dyn crate::plugin_port::ScopeRunner>> {
            Some(Box::new(StructRunner {
                metas: vec![crate::plugin_port::PluginMeta {
                    name: Arc::from("p"),
                    tier: PluginTier::FirstParty,
                }],
            }))
        }
        fn governor(&self) -> Arc<crate::plugin_port::Governor> {
            Arc::new(crate::plugin_port::Governor::default())
        }
        fn scope_holds(&self, _open: &crate::plugin_port::ScopeSpec, _url: &str) -> bool {
            true
        }
        fn structure_enabled(&self) -> bool {
            self.enabled.load(std::sync::atomic::Ordering::Relaxed)
        }
        fn set_structure_enabled(&self, on: bool) {
            self.enabled.store(on, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[test]
    fn a_live_structure_toggle_is_applied_to_the_open_bridge() {
        let enabled = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let service: Arc<dyn crate::plugin_port::PluginService> = Arc::new(StructSvc {
            enabled: Arc::clone(&enabled),
        });
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![
                with_class(node(1, SemRole::DocumentWeb, None), "layout"),
                with_class(node(2, SemRole::Paragraph, None), "pane"),
                with_class(node(3, SemRole::Paragraph, None), "pane"),
            ]),
            kids(1, &[2, 3]),
        ]);
        assert!(s.has_structure());
        assert_eq!(s.groups(SrcNodeId(1)).len(), 1);
        enabled.store(false, std::sync::atomic::Ordering::Relaxed);
        s.sync_structure_enabled();
        assert!(!s.has_structure(), "the bridge follows the live off switch");
        assert!(s.groups(SrcNodeId(1)).is_empty());
        enabled.store(true, std::sync::atomic::Ordering::Relaxed);
        s.sync_structure_enabled();
        assert!(s.has_structure());
        assert_eq!(s.groups(SrcNodeId(1)).len(), 1);
    }

    #[test]
    fn an_unverified_document_gets_no_url_scoped_plugin() {
        // The service refuses an unverified scope; the stage then runs exactly as without.
        let (service, jobs) = svc_with(true, true);
        let mut s =
            FuseStage::new(setup()).with_plugins(service, Arc::from("web.telegram.org"), 1, false);
        let mut batch = vec![reset(1), hint("https://web.telegram.org/a/")];
        batch.extend(chat_doc("Alice"));
        s.apply(&batch);
        assert_eq!(name_of(&s, 2).as_deref(), Some("AL Alice 15:00"));
        assert_eq!(*jobs.lock().unwrap(), 0);
        // The same page from a verified peer is served.
        let (service, _) = svc_with(true, true);
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        s.apply(&batch);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Alice!"));
    }

    fn rec_flagged(
        role: SemRole,
        name: Option<&str>,
        flags: gorca_model::sem::SemFlags,
    ) -> Arc<SrcRecord> {
        let mut r = SrcRecord::default();
        r.sem.role = role;
        r.sem.flags = flags;
        r.name = name.map(Arc::from);
        r.known = GroupMask::EMPTY;
        r.known.set(Group::Role, true);
        r.known.set(Group::Name, true);
        r.known.set(Group::Flags, true);
        Arc::new(r)
    }

    fn node_flagged(
        id: u64,
        role: SemRole,
        name: Option<&str>,
        flags: gorca_model::sem::SemFlags,
    ) -> SrcNode {
        SrcNode {
            id: SrcNodeId(id),
            role: Role::Unknown,
            states: StateSet::default(),
            name: name.map(Arc::from),
            text: name.map(Arc::from),
            attrs: AttrMap::default(),
            local: None,
            rec: Some(rec_flagged(role, name, flags)),
            synth_role: SemRole::Unknown,
        }
    }

    fn settle(s: &mut FuseStage) {
        for _ in 0..100_000 {
            if s.pending() == 0 {
                return;
            }
            s.step();
        }
        panic!("fusion stage did not settle");
    }

    fn is_secret(s: &FuseStage, id: u64) -> bool {
        s.sem(SrcNodeId(id))
            .is_some_and(|e| e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET))
    }

    fn entry_secret(s: &FuseStage, id: u64) -> bool {
        s.sem(SrcNodeId(id))
            .is_some_and(|e| e.sem.role == SemRole::PasswordBox || is_secret(s, id))
    }

    #[test]
    fn x5_sensitive_app_marks_every_document_node_and_synthetic_run_secret() {
        for depth in [70usize, 512] {
            let mut s = FuseStage::new(setup()).with_sensitive_app(true);
            let mut nodes = vec![node_flagged(
                1,
                SemRole::DocumentWeb,
                Some("Vault"),
                gorca_model::sem::SemFlags::empty(),
            )];
            let mut parent = 1u64;
            for i in 0..depth {
                let id = 2 + i as u64;
                nodes.push(node_flagged(
                    id,
                    SemRole::Generic,
                    None,
                    gorca_model::sem::SemFlags::empty(),
                ));
                parent = id;
            }
            let canary = parent + 1;
            nodes.push(node_flagged(
                canary,
                SemRole::StaticText,
                Some("x5-canary"),
                gorca_model::sem::SemFlags::empty(),
            ));
            let mut batch = vec![reset(1), DocDelta::Upsert(nodes)];
            for i in 0..depth {
                let id = 2 + i as u64;
                batch.push(kids(id - 1, &[id]));
            }
            batch.push(kids(parent, &[canary]));
            s.apply(&batch);
            settle(&mut s);
            for id in 1..=canary {
                assert!(is_secret(&s, id), "depth {depth}: node {id} must be secret");
            }
            assert_eq!(name_of(&s, canary).as_deref(), Some("x5-canary"));

            // A synthetic text run (no source record) is marked too.
            let syn = canary + 1;
            let mut syn_node = SrcNode::placeholder(SrcNodeId(syn));
            syn_node.synth_role = SemRole::StaticText;
            syn_node.text = Some(Arc::from("x5-synthetic"));
            s.apply(&[DocDelta::Upsert(vec![syn_node]), kids(canary, &[syn])]);
            settle(&mut s);
            assert!(
                is_secret(&s, syn),
                "depth {depth}: synthetic run must be secret"
            );
        }
    }

    #[test]
    fn x6_modal_dialog_with_a_password_marks_its_whole_subtree_secret() {
        let mut s = FuseStage::new(setup());
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                node_flagged(
                    2,
                    SemRole::Dialog,
                    Some("Unlock"),
                    gorca_model::sem::SemFlags::MODAL,
                ),
                node(3, SemRole::Heading, Some("Enter password")),
                node_flagged(
                    4,
                    SemRole::PasswordBox,
                    Some("Password"),
                    gorca_model::sem::SemFlags::empty(),
                ),
                node(5, SemRole::StaticText, Some("modal-canary")),
                node(6, SemRole::StaticText, Some("outside-visible")),
                // A modal dialog without a password node is not excluded.
                node_flagged(
                    7,
                    SemRole::Dialog,
                    Some("Info"),
                    gorca_model::sem::SemFlags::MODAL,
                ),
                node(8, SemRole::StaticText, Some("info-visible")),
                // A password in a non-modal dialog marks only the password node itself.
                node(9, SemRole::Dialog, Some("Palette")),
                node_flagged(
                    10,
                    SemRole::PasswordBox,
                    Some("Search"),
                    gorca_model::sem::SemFlags::empty(),
                ),
                node(11, SemRole::StaticText, Some("palette-visible")),
            ]),
            kids(1, &[2, 6, 7, 9]),
            kids(2, &[3, 4, 5]),
            kids(7, &[8]),
            kids(9, &[10, 11]),
        ]);
        settle(&mut s);
        for id in 2..=5 {
            assert!(
                is_secret(&s, id),
                "modal password dialog node {id} must be secret"
            );
        }
        assert!(!is_secret(&s, 1), "document root stays visible");
        assert!(
            !is_secret(&s, 6),
            "sibling outside the dialog stays visible"
        );
        assert!(
            !is_secret(&s, 7),
            "modal dialog without a password is not secret"
        );
        assert!(
            !is_secret(&s, 8),
            "subtree of a modal dialog without a password stays visible"
        );
        assert!(entry_secret(&s, 10), "the password node itself is secret");
        assert!(
            !is_secret(&s, 9),
            "a non-modal dialog itself is not excluded"
        );
        assert!(
            !is_secret(&s, 11),
            "a non-modal dialog subtree is not excluded"
        );
        assert!(
            s.take_x6_marked(),
            "X-6 marking must be reported for representation invalidation"
        );
        assert!(!s.take_x6_marked(), "the marker is taken once");
    }
    #[test]
    fn x6_verified_shell_polkit_and_nested_lock_window_prompts_are_secret() {
        let build = |s: &mut FuseStage| {
            s.apply(&[
                reset(1),
                DocDelta::Upsert(vec![
                    node(1, SemRole::DocumentWeb, None),
                    node(2, SemRole::Window, Some("Main stage")),
                    node(3, SemRole::Window, Some("Unlock")),
                    node(
                        4,
                        SemRole::StaticText,
                        Some("Click or press a key to unlock"),
                    ),
                    node_flagged(
                        5,
                        SemRole::PasswordBox,
                        Some("Password"),
                        gorca_model::sem::SemFlags::empty(),
                    ),
                    node(6, SemRole::StaticText, Some("lock-error-canary")),
                    node(7, SemRole::StaticText, Some("top-bar-visible")),
                    node(8, SemRole::Dialog, Some("Authentication Required")),
                    node(9, SemRole::StaticText, Some("polkit-canary")),
                    node_flagged(
                        10,
                        SemRole::PasswordBox,
                        Some("Password"),
                        gorca_model::sem::SemFlags::empty(),
                    ),
                    node(11, SemRole::Button, Some("Cancel")),
                    node(12, SemRole::Dialog, Some("Volume")),
                    node(13, SemRole::StaticText, Some("volume-dialog-visible")),
                ]),
                kids(1, &[2, 8, 12]),
                kids(2, &[3, 7]),
                kids(3, &[4, 5, 6]),
                kids(8, &[9, 10, 11]),
                kids(12, &[13]),
            ]);
        };
        let mut shell = FuseStage::new(setup()).with_shell_prompt(true);
        build(&mut shell);
        settle(&mut shell);
        for id in [3, 4, 5, 6, 8, 9, 10, 11] {
            assert!(
                is_secret(&shell, id),
                "verified Shell prompt node {id} must be secret"
            );
        }
        for id in [1, 2, 7, 12, 13] {
            assert!(
                !is_secret(&shell, id),
                "node {id} outside the prompt subtrees stays visible"
            );
        }
        // Without the verified Shell flag, the Shell shapes are ordinary windows/dialogs: only
        // the password fields are secret.
        let mut ordinary = FuseStage::new(setup());
        build(&mut ordinary);
        settle(&mut ordinary);
        for id in [2, 3, 4, 6, 7, 8, 9, 11, 12, 13] {
            assert!(
                !is_secret(&ordinary, id),
                "non-shell node {id} must stay visible"
            );
        }
        assert!(entry_secret(&ordinary, 5));
        assert!(entry_secret(&ordinary, 10));
    }
    #[test]
    fn x5_live_reload_masks_open_plugin_rows_and_waiting_rows() {
        let (service, jobs) = svc(false);
        let mut s = FuseStage::new(setup()).with_plugins(service, Arc::from("firefox"), 1, true);
        let mut batch = vec![reset(1)];
        batch.extend(chat_doc("Alice"));
        s.apply(&batch);
        assert_eq!(name_of(&s, 2).as_deref(), Some("Alice!"));
        assert_eq!(*jobs.lock().unwrap(), 1);
        let idx = |st: &FuseStage, id: u64| st.ids[&SrcNodeId(id)].0;
        {
            let (b, _) = s.plugins.as_ref().unwrap().open.as_ref().unwrap();
            let row = b.row(idx(&s, 2)).expect("plugin row");
            assert!(!row.secret, "the watched row is visible before the reload");
            assert!(!row.name.as_deref().unwrap_or("").is_empty());
        }
        let changed = s.mark_sensitive_app();
        assert!(
            changed.contains(&SrcNodeId(2)) && changed.contains(&SrcNodeId(3)),
            "the translator is told the reloaded nodes: {changed:?}"
        );
        {
            let (b, _) = s.plugins.as_ref().unwrap().open.as_ref().unwrap();
            for id in [1, 2, 3] {
                let row = b.row(idx(&s, id)).expect("plugin row");
                assert!(row.secret, "node {id} plugin row must be secret");
                assert!(row.text.is_none(), "node {id} plugin row text dropped");
            }
        }
        assert!(
            !name_of(&s, 2).as_deref().is_some_and(|n| n.ends_with('!')),
            "the plugin-derived name is retracted by the masking"
        );
        assert!(
            is_secret(&s, 2),
            "the reloaded node is secret in the fused entry"
        );
        assert!(is_secret(&s, 3), "child text is secret in the fused entry");

        // A URL-waiting scope (no URL yet) has rows waiting outside the bridge: mask them too.
        let (service2, _) = svc(true);
        let mut s2 = FuseStage::new(setup()).with_plugins(service2, Arc::from("firefox"), 1, true);
        let mut batch2 = vec![reset(1)];
        batch2.extend(chat_doc("Alice"));
        s2.apply(&batch2);
        assert!(s2.plugins.as_ref().unwrap().open.is_none());
        let idx2 = s2.ids[&SrcNodeId(2)].0;
        assert!(
            s2.plugins.as_ref().unwrap().waiting.contains_key(&idx2),
            "the waiting row is stored"
        );
        s2.mark_sensitive_app();
        {
            let pl = s2.plugins.as_ref().unwrap();
            assert!(!pl.waiting.is_empty());
            for (id, row) in &pl.waiting {
                assert!(row.secret, "waiting row {id} must be secret");
                assert!(row.text.is_none(), "waiting row {id} text dropped");
            }
        }
        assert!(is_secret(&s2, 2));
    }

    #[test]
    fn plugin_hints_are_fresh_across_node_removal_reset_and_close() {
        use crate::hints::{HintEntry, HintGroup, HintValue, NavHint};
        let hints = Arc::new(PluginHints::new());
        let mut s = FuseStage::new(setup()).with_hints(Arc::clone(&hints));
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                node(2, SemRole::Button, Some("Go")),
            ]),
            kids(1, &[2]),
        ]);
        let entry = || HintEntry {
            group: HintGroup::NavQuicknavHint,
            value: HintValue::Nav(NavHint {
                class_code: 7,
                priority_milli: 500,
                confidence_milli: 950,
            }),
            source: Arc::from("p0"),
            tier: TrustTier::T2FirstParty,
            p_milli: 850,
            hedged: false,
        };
        hints.set(SrcNodeId(2), entry());
        assert!(!hints.lookup(SrcNodeId(2)).is_empty());
        // Removing the node releases its hints: a later node cannot inherit stale provenance.
        s.apply(&[DocDelta::Children {
            parent: SrcNodeId(1),
            children: smallvec::SmallVec::new(),
        }]);
        assert!(hints.lookup(SrcNodeId(2)).is_empty());
        // A reset clears every hint of the replaced document.
        s.apply(&[
            DocDelta::Upsert(vec![node(2, SemRole::Button, Some("Go"))]),
            kids(1, &[2]),
        ]);
        hints.set(SrcNodeId(2), entry());
        s.apply(&[
            reset(1),
            DocDelta::Upsert(vec![node(1, SemRole::DocumentWeb, None)]),
        ]);
        assert!(hints.is_empty());
        hints.set(SrcNodeId(1), entry());
        s.close();
        assert!(hints.is_empty(), "closing the stage drops its hints");
    }

    use crate::fact_runtime::{FactEngine, extension_identity, simple_descriptor};
    use gorca_fact_api::{AnchorKinds, GrantRequest, OfferOutcome, Scope};
    use gorca_model::fact::{
        Basis, Confidence, Fact, FactValue, PropValue, SourceId, SrcSeq, Subject,
    };

    fn doc_test_source(engine: &FactEngine, scope: Scope, name: &str) -> SourceId {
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

    fn doc_desc_fact(key: NodeKey, text: &str, seq: u64, ttl_ms: Option<u32>) -> Fact {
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

    fn doc_desc(s: &FuseStage, id: u64) -> Option<String> {
        s.sem(SrcNodeId(id))
            .and_then(|e| e.sem.description().map(str::to_owned))
    }

    fn runtime_doc(app: AppId, doc: u64) -> (FactEngine, FuseStage, Scope) {
        let scope = doc_scope(app, doc);
        let engine = FactEngine::with_virtual_clock(1_000);
        let stage =
            FuseStage::new(setup()).with_fact_runtime(FactRuntime::new(engine.clone(), scope));
        (engine, stage, scope)
    }

    fn doc_batch() -> Vec<DocDelta> {
        vec![
            reset(1),
            DocDelta::Upsert(vec![
                node(1, SemRole::DocumentWeb, None),
                node(2, SemRole::Link, Some("Home")),
            ]),
            kids(1, &[2]),
        ]
    }

    #[test]
    fn runtime_source_fact_admits_and_expires_by_ttl_in_a_document() {
        let app = AppId {
            connector: ConnectorId(3),
            serial: 7,
        };
        let (engine, mut s, scope) = runtime_doc(app, 1);
        s.apply(&doc_batch());
        assert_eq!(doc_desc(&s, 2), None);
        let idx = s.ids[&SrcNodeId(2)];
        let key = doc_node_key(app, idx);
        let source = doc_test_source(&engine, scope, "docext");
        assert_eq!(
            engine.offer(source, scope, doc_desc_fact(key, "doc note", 1, Some(100))),
            OfferOutcome::Accepted
        );
        s.step();
        assert_eq!(doc_desc(&s, 2).as_deref(), Some("doc note"));
        engine.advance_clock_ms(200);
        let _ = engine.tick();
        s.step();
        assert_eq!(doc_desc(&s, 2), None);
        assert_eq!(engine.diagnostics().sources[0].registers, 0);
    }

    #[test]
    fn runtime_document_scope_closes_and_resets_cleanly() {
        let app = AppId {
            connector: ConnectorId(3),
            serial: 8,
        };
        let (engine, mut s, scope) = runtime_doc(app, 2);
        s.apply(&doc_batch());
        let idx = s.ids[&SrcNodeId(2)];
        let key = doc_node_key(app, idx);
        let source = doc_test_source(&engine, scope, "docclose");
        assert_eq!(
            engine.offer(source, scope, doc_desc_fact(key, "kept", 1, None)),
            OfferOutcome::Accepted
        );
        s.step();
        assert_eq!(doc_desc(&s, 2).as_deref(), Some("kept"));
        // A reset of the document closes the previous scope: its sources are detached and
        // released, and their facts do not survive into the new page.
        s.apply(&doc_batch());
        assert!(engine.health().is_empty());
        assert_eq!(doc_desc(&s, 2), None);
        // A new source on the reset document works, and retiring the stage releases it.
        let idx2 = s.ids[&SrcNodeId(2)];
        let key2 = doc_node_key(app, idx2);
        let src2 = doc_test_source(&engine, scope, "docclose2");
        assert_eq!(
            engine.offer(src2, scope, doc_desc_fact(key2, "after reset", 1, None)),
            OfferOutcome::Accepted
        );
        s.step();
        assert_eq!(doc_desc(&s, 2).as_deref(), Some("after reset"));
        assert!(!engine.health().is_empty());
        s.close();
        assert!(engine.health().is_empty());
    }

    #[test]
    fn runtime_source_facts_are_order_independent_across_two_sources() {
        let app = AppId {
            connector: ConnectorId(3),
            serial: 9,
        };
        let mut results = Vec::new();
        for reverse in [false, true] {
            let (engine, mut s, scope) = runtime_doc(app, 3);
            s.apply(&doc_batch());
            let idx = s.ids[&SrcNodeId(2)];
            let key = doc_node_key(app, idx);
            let a = doc_test_source(&engine, scope, "order-a");
            let b = doc_test_source(&engine, scope, "order-b");
            let fa = doc_desc_fact(key, "older", 1, None);
            let fb = doc_desc_fact(key, "newer", 2, None);
            if reverse {
                assert_eq!(engine.offer(b, scope, fb), OfferOutcome::Accepted);
                assert_eq!(engine.offer(a, scope, fa), OfferOutcome::Accepted);
            } else {
                assert_eq!(engine.offer(a, scope, fa), OfferOutcome::Accepted);
                assert_eq!(engine.offer(b, scope, fb), OfferOutcome::Accepted);
            }
            s.step();
            results.push(doc_desc(&s, 2));
        }
        assert_eq!(results[0], results[1]);
        assert!(results[0].is_some(), "the fused description is stable");
    }
}
