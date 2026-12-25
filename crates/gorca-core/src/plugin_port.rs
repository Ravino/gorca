// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin port of the fusion writers (ADR-0026 section 2.4.6, M18a): how an app actor or a
//! document actor hands `derive` jobs to plugin actors and admits their facts.
//!
//! The core names no WASM runtime: [`PluginService`] and [`ScopeRunner`] are implemented by the
//! daemon over `gorca-plugin-host`. Everything that decides *what* may become a fact lives here,
//! in the node's single writer (SM-8):
//!
//! * **PF-2 S0-only views.** The rows a plugin can read ([`Row`]) are built by the writer from
//!   the primary's observed record, never from a fused entry, so no plugin sees any plugin's
//!   patch, hide or category (and a W-lane read cannot depend on another plugin's output).
//! * **PF-4 trigger rule.** A job is created only by a change of the S0 projection of a node
//!   ([`PluginBridge::upsert`]), by a new `[[watch]]` match, by attach, or by the first focus of
//!   a node that has no live fact. Admitting a fact enqueues nothing, so a plugin's output can
//!   never re-trigger it.
//! * **PF-7 / MQ-2 revision token.** Every reply carries `(t, R)`: the writer turn of the
//!   snapshot and the set of nodes the call read. The facts are admitted only if no node of `R`
//!   changed after `t`; otherwise they are dropped and the targets re-derived. A live token goes
//!   stale (its facts are retracted and the target re-derived) when a node of its `R` changes.
//! * **One wait per keypress path.** [`Governor`] lets exactly one writer of a keypress path take
//!   the bounded wait; the other sends its jobs and publishes without waiting.
//! * **Stratum by tier.** A computed patch of a first-party plugin is S1 and plain; of a
//!   user-trusted third party S1 and tainted; everything else, and every `inferred` fact, is S4
//!   and hedged (ADR-0026 section 2.6).
//!
//! Nothing here blocks except the single bounded wait inside [`ScopeRunner::interactive`].

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gorca_fact_api::{
    AnchorKinds, EvidenceMask, GrantPolicy, GrantRequest, InputNeeds, Scope, SourceDescriptor,
    all_semantic_groups,
};
use gorca_fuse::{Ivm, NodeIdx, PatchSource, Quirks, Val, Write};
use gorca_model::IdentityEvidence;
use gorca_model::fact::{
    Basis, Confidence, Fact, FactValue as ModelFactValue, SourceId, SrcSeq, Subject,
};
use gorca_model::sem::{
    Check, Group, GroupClass, GroupCode, Select, SemFlags, SemRole, SourceClass, TrustTier,
};

use crate::hints::{HintEntry, HintGroup, HintValue, parse_nav_hint};

use crate::fact_runtime::{
    FactEngine, FactNodeIndex, FactSourceSpec, extension_identity, write_to_fact_value,
};
use gorca_model::synth::{
    MAX_VGROUP_MEMBERS, MAX_VGROUPS_PER_OWNER, MemberSpec, SpanSpec, SynthKey, SynthPlan,
    VGroupSpec,
};
use gorca_model::{ExtentOwner, NodeExtent, NodeKey, NodePolicy, VAction, VActs, VSelector};

pub mod input;
pub use input::{InputDecl, InputOn};

/// The shared interactive deadline measured from the start of the writer turn (ADR-0026 r4).
pub const INTERACTIVE_WINDOW_NS: u64 = 300_000;
/// Writer turns within this window of a wait belong to the same keypress path.
pub const PATH_WINDOW_NS: u64 = 2_000_000;
/// A writer takes an interactive wait at most once per this long (flapping focus).
pub const WAIT_EVERY_NS: u64 = 20_000_000;
/// Focus-chain nodes considered for an interactive handoff.
pub const MAX_INTERACTIVE_NODES: usize = 16;
/// Nodes per background job.
pub const MAX_BATCH: usize = 64;

/// Dirty nodes in a plugin's first background job, before its cost per node is known.
const BG_BATCH_START: usize = 4;
/// Largest adaptive background job: bounded by what a call may return in text (B-6) as well.
const BG_BATCH_MAX: u32 = 32;
/// The share of the background grant (1 ms) one job is sized for, in microseconds: the host
/// watchdog traps at four grants, and the plugin thread shares the machine with the desktop.
const BG_JOB_TARGET_US: f64 = 250.0;
/// Dirty nodes held per plugin; beyond it the oldest are dropped (counted).
pub const MAX_PENDING: usize = 4096;
/// Live list-extent claims per plugin per scope (ADR-0030 section 2.8, ADR-0029 SN-6).
const MAX_EXTENT_CLAIMS: usize = 64;
/// Depth and size of the subtree snapshot taken for a target (the import bounds).
pub const SNAPSHOT_DEPTH: usize = 8;
/// Nodes of a target's subtree in a snapshot.
pub const SNAPSHOT_NODES: usize = 256;
/// Ancestors included in a snapshot.
pub const SNAPSHOT_ANCESTORS: usize = 8;

/// Cause codes handed to `derive`.
pub mod cause {
    /// First derivation of a watched node.
    pub const ATTACH: u8 = 0;
    /// The node (or a node it read) changed.
    pub const CHANGED: u8 = 1;
    /// The node holds the focus and has no live fact.
    pub const FOCUS: u8 = 2;
}

// ------------------------------------------------------------------------------------------
// Scope, rows, snapshots
// ------------------------------------------------------------------------------------------

/// What a plugin scope is (one application, one document of it).
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeSpec {
    /// The core's application identity.
    pub app: Arc<str>,
    /// The document URL, set only for a document scope and only when a loaded manifest has a URL
    /// glob (privacy).
    pub url: Option<Arc<str>>,
    /// Engine registry code.
    pub engine: u16,
    /// The identity was verified from the peer's credentials ([`scope_identity`]).
    pub verified: bool,
    /// A document scope (one web document, K2 plugins); else an application scope (K1).
    pub doc: bool,
    /// The document generation this scope is bound to (ADR-0031 SC-2): a navigation starts a new
    /// generation, the scope of the old one is closed before the new one's first row is shown to
    /// any plugin, and a job, read or fact of another generation is refused. 0 for an
    /// application scope.
    pub generation: u64,
    /// Verified identity evidence of the application peer (ADR-0031 §2.11.1); `Unknown` when
    /// unverified (fail closed).
    pub evidence: IdentityEvidence,
    /// The peer's uid equals gorca's (SS-0 uid rule; false fails closed).
    pub same_uid: bool,
    /// The scope contains a terminal node (SS-5 deferred: third-party plugins stay off it).
    pub has_terminal: bool,
}

/// The S0 projection of one node a plugin may read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    /// `SemRole` code of the observed role.
    pub role: u16,
    /// State bits, see [`state_bits`].
    pub states: u64,
    /// Observed accessible name.
    pub name: Option<Arc<str>>,
    /// Cached text content.
    pub text: Option<Arc<str>>,
    /// Neutral attribute `tag`.
    pub tag: Option<Arc<str>>,
    /// Neutral attribute `class`.
    pub class: Option<Arc<str>>,
    /// Neutral attribute `aria-role`.
    pub aria_role: Option<Arc<str>>,
    /// Neutral attribute `id`.
    pub dom_id: Option<Arc<str>>,
    /// A secret node (password): absent from every read (AC-1, SS-3).
    pub secret: bool,
}

/// The state bits of a row (WIT `states`): the `flags` group of the observed record in the low
/// 32 bits and the structural bits of the source's states (showing, visible, defunct, focusable,
/// focused, multi-line, active: `StructFlags`) in the next 8. Both are facts of the observed view;
/// no spoken state of the fused entry is in them.
pub fn state_bits(flags: gorca_model::sem::SemFlags, st: gorca_model::StructFlags) -> u64 {
    u64::from(flags.bits()) | (u64::from(st.bits()) << 32)
}

impl Row {
    /// True when the node is a secret one by its role.
    pub fn is_secret_role(role: SemRole) -> bool {
        gorca_present::is_secret_role(role)
    }

    /// The S0 row of `snap` from `rec` (the primary's observed record): no fused entry, no
    /// other plugin's output (PF-2).
    pub fn from_record(snap: &gorca_model::NodeSnapshot, rec: &gorca_model::sem::SrcRecord) -> Row {
        Row {
            role: rec.sem.role.code(),
            states: state_bits(rec.sem.flags, snap.struct_state().flags()),
            name: rec.name.clone(),
            text: None,
            tag: (!rec.tag.is_empty()).then(|| Arc::from(rec.tag.as_str())),
            class: rec.class.clone(),
            aria_role: rec.aria_role.clone(),
            dom_id: rec.dom_id.clone(),
            secret: crate::doc_actor::fuse::rec_is_secret(rec),
        }
    }

    /// The S0 row of `snap`, or `None` when it carries no source record.
    pub fn from_snapshot(snap: &gorca_model::NodeSnapshot) -> Option<Row> {
        Some(Self::from_record(snap, snap.sem().rec.as_deref()?))
    }

    /// The neutral attribute `key` (`tag`, `class`, `aria-role`, `id`).
    pub fn attr(&self, key: &str) -> Option<&str> {
        match key {
            "tag" => self.tag.as_deref(),
            "class" => self.class.as_deref(),
            "aria-role" => self.aria_role.as_deref(),
            "id" | "accessible-id" => self.dom_id.as_deref(),
            _ => None,
        }
    }
}

/// One row in a snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrozenRow {
    /// The S0 row.
    pub row: Row,
    /// Slot generation (a reused slot is a different node).
    pub generation: u16,
    /// Parent index.
    pub parent: Option<u32>,
    /// Child indices in order.
    pub children: Vec<u32>,
}

/// Multiplicative hasher for small integer node indices: a snapshot is read by every import of
/// every plugin, and SipHash on a `u32` key was a visible share of a call (M18a-4). Not a
/// security boundary: keys are host-side indices, never guest-chosen hash inputs that matter
/// (a guest handle is verified by MAC first and only then looked up).
#[derive(Clone, Copy, Debug, Default)]
pub struct IndexHasher(u64);

impl std::hash::Hasher for IndexHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 ^= self.0 >> 29;
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
}

/// A `HashMap` with [`IndexHasher`] (small integer keys the bridge itself produces).
pub type FastMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<IndexHasher>>;
/// A `HashSet` with [`IndexHasher`].
pub type FastSet<K> = HashSet<K, std::hash::BuildHasherDefault<IndexHasher>>;

/// Rows by node index.
pub type RowMap = HashMap<u32, FrozenRow, std::hash::BuildHasherDefault<IndexHasher>>;

/// The immutable snapshot a job reads (`FrozenRows`, ADR-0026 section 2.4.6).
#[derive(Clone, Debug, Default)]
pub struct FrozenRows {
    /// The scope.
    pub scope: ScopeSpec,
    /// Rows by node index.
    pub rows: RowMap,
}

/// The tree structure of the writer's engine (S0 structure, PF-2).
pub trait Tree {
    /// Parent of `n`.
    fn parent(&self, n: u32) -> Option<u32>;
    /// Children of `n` in order.
    fn children(&self, n: u32) -> Vec<u32>;
}

// ------------------------------------------------------------------------------------------
// Runner contract
// ------------------------------------------------------------------------------------------

/// Trust of a plugin as the writer needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginTier {
    /// T2: built from this repository and pinned.
    FirstParty,
    /// A third party the user marked trusted.
    TrustedThirdParty,
    /// A third party (or a plugin under development).
    Untrusted,
}

/// A plugin of a scope.
#[derive(Clone, Debug)]
pub struct PluginMeta {
    /// Stable plugin id (orders ties).
    pub name: Arc<str>,
    /// Trust tier.
    pub tier: PluginTier,
}

/// One dirty node of a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dirty {
    /// Node index.
    pub node: u32,
    /// Matching `[[watch]]` id.
    pub watch: u16,
    /// Cause code.
    pub cause: u8,
}

/// A `derive` job.
#[derive(Clone, Debug)]
pub struct Job {
    /// Index into [`ScopeRunner::plugins`].
    pub plugin: usize,
    /// Writer turn of the snapshot.
    pub t: u64,
    /// Dirty nodes.
    pub nodes: Vec<Dirty>,
    /// The snapshot.
    pub rows: Arc<FrozenRows>,
}

/// A value of an asserted fact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FactValue {
    /// Explicit absence.
    Absent,
    /// Registry code.
    Code(u16),
    /// Bits.
    Bits(u64),
    /// Number.
    Number(u32),
    /// Text.
    Text(Arc<str>),
    /// Boolean.
    Truth(bool),
    /// A list/set position (`prop-value::position`). Refused as `NotAdmitted(setpos)` by the
    /// core (LP-1, ADR-0030 section 2.8); kept distinct so the refusal is visible.
    Position {
        /// 1-based position.
        index: u32,
        /// Declared total.
        count: u32,
    },
}

/// One fact effect of a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactEffect {
    /// Target node.
    pub node: u32,
    /// Group code.
    pub group: u16,
    /// Value; `None` is a retract.
    pub value: Option<FactValue>,
    /// `layer = patch` (else `inferred`).
    pub patch: bool,
}

/// One `facts.hide` / `facts.unhide` effect of a call (ADR-0022 section 2.9, ADR-0026 CR-4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HideEffect {
    /// Target node.
    pub node: u32,
    /// True for `hide`, false for `unhide`.
    pub hide: bool,
}

/// One `structure.set-extent` effect of a call (ADR-0030 RL-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtentEffect {
    /// Target node index.
    pub node: u32,
    /// True for `open-ended`, false for `unknown` (withdraw this plugin's claim).
    pub open_ended: bool,
}

/// Where a manifest `[[vaction]]` row applies (native matcher, ADR-0028 G-7).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VActionOn {
    /// Every node the plugin's `[[watch]]` selector with this id matches.
    Watch(u16),
    /// Every node the plugin's `[[selector]]` with this id matches.
    Selector(u16),
}

/// One manifest virtual-action row in the core's terms (ADR-0028 §2.7).
#[derive(Clone, Debug)]
pub struct VActionDecl {
    /// Where the row applies.
    pub on: VActionOn,
    /// The action template (owner, id, label, kind, plan). Its `basis` is set at admission.
    pub action: VAction,
}

/// One `vactions` effect of a call: offer or withdraw, already resolved to the core model.
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum VActionEffect {
    /// `vactions.offer` on host node `node`.
    Offer {
        /// Host node index.
        node: u32,
        /// The action (owner set; label resolved; basis filled at admission).
        action: VAction,
    },
    /// `vactions.withdraw` of owner-local action `id` on host node `node`.
    Withdraw {
        /// Host node index.
        node: u32,
        /// Owner-local action id.
        id: u16,
    },
}

/// Where a manifest `[[vgroup]]` row's declared parent is matched (ADR-0029).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VGroupOn {
    /// Every node a `[[watch]]` selector with this id matches.
    Watch(u16),
    /// Every node a `[[selector]]` with this id matches.
    Selector(u16),
}

/// One manifest virtual-container row in the core's terms (ADR-0029 §2.6).
#[derive(Clone, Debug)]
pub struct VGroupDecl {
    /// Where the declared parent is matched.
    pub on: VGroupOn,
    /// Owner, role, resolved name and span.
    pub spec: VGroupSpec,
}

/// One `structure.group`/`ungroup` effect of a call (ADR-0029).
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum GroupEffect {
    /// `structure.group` on `parent`.
    Group {
        /// Parent node index.
        parent: u32,
        /// The declaration with its resolved owner and name; member node indices are engine
        /// indices.
        spec: VGroupSpec,
    },
    /// `structure.ungroup` of owner-local `id` on `parent`.
    Ungroup {
        /// Parent node index.
        parent: u32,
        /// Owner-local container id.
        id: u16,
    },
}

/// How a job ended.
#[derive(Clone, Debug)]
pub enum ReplyBody {
    /// Returned normally.
    Done {
        /// Fact effects.
        effects: Vec<FactEffect>,
        /// Hide/unhide existence effects (`facts.hide`/`facts.unhide`).
        hides: Vec<HideEffect>,
        /// Selector-targeted hide effects the caller could not resolve; counted, not applied.
        hides_unsupported: u32,
        /// List extent claims (`structure.set-extent`), admitted under the same token.
        extents: Vec<ExtentEffect>,
        /// Virtual-action offers and withdrawals (`vactions.*`, ADR-0028), admitted under the
        /// same token.
        vacts: Vec<VActionEffect>,
        /// Virtual-container declarations and withdrawals (`structure.*`, ADR-0029), admitted
        /// under the same token.
        groups: Vec<GroupEffect>,
        /// Read set R.
        reads: Vec<u32>,
        /// More than the cap was read: the scope-wide stamp applies.
        overflow: bool,
        /// Microseconds the call took in the plugin (0: not measured). Sizes the next batch.
        exec_us: u32,
    },
    /// Dropped without facts (fault, overrun, skipped slot, cancelled/displaced by a newer job).
    Failed {
        /// The targets still need a derivation (displaced, skipped).
        requeue: bool,
        /// The call itself failed (watchdog, fuel, malformed): the next batch is smaller.
        fault: bool,
    },
    /// The plugin was masked (backoff, disabled, quarantined): its facts leave the model.
    Masked,
    /// The plugin is back after a backoff.
    Unmasked,
}

/// A reply of the runner to the writer.
#[derive(Clone, Debug)]
pub struct Reply {
    /// Plugin index.
    pub plugin: usize,
    /// Turn of the job's snapshot.
    pub t: u64,
    /// The job's target nodes.
    pub targets: Vec<u32>,
    /// Outcome.
    pub body: ReplyBody,
}

/// What an interactive handoff produced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Handoff {
    /// Jobs sent.
    pub asked: u32,
    /// Replies that arrived before the wait ended.
    pub arrived: u32,
    /// Time spent waiting, ns.
    pub waited_ns: u64,
}

/// The plugins of one scope, as a writer sees them.
pub trait ScopeRunner: Send {
    /// The plugins, indexed.
    fn plugins(&self) -> &[PluginMeta];
    /// The ADR-0024 fact-source declaration of each plugin, indexed like
    /// [`ScopeRunner::plugins`]. `None` means the plugin has no `contribute-facts` grant and its
    /// facts are dropped (fail closed). The daemon overrides this with the package tier, the
    /// manifest's `[permissions.contribute-facts]` and the effective grants; the default gives
    /// built-in and test runners the standard inferred grant for their trust tier.
    fn fact_sources(&self, policy: GrantPolicy) -> Vec<Option<FactSourceSpec>> {
        default_fact_sources(self.plugins(), policy)
    }
    /// `[[watch]]` matches of a row: `(plugin, watch id)`. Native, cheap, no guest code.
    fn watches(&self, row: &Row) -> Vec<(usize, u16)>;
    /// The manifest `[[vaction]]` rows of each plugin (ADR-0028 §2.7), indexed like
    /// [`ScopeRunner::plugins`]. A plugin without the `offer-actions` grant has none.
    fn vaction_decls(&self) -> Vec<Vec<VActionDecl>> {
        Vec::new()
    }
    /// Every `(plugin, decl index)` whose manifest `[[vaction]]` row applies to `row` (native
    /// matcher: `on = { watch = N }` or `{ selector = N }`).
    fn vaction_matches(&self, _row: &Row) -> Vec<(usize, usize)> {
        Vec::new()
    }
    /// The manifest `[[selector]]` definitions of each plugin, carried with the actions that use
    /// them (for `sub-match` resolution and `await-node`).
    fn vaction_selectors(&self) -> Vec<Vec<VSelector>> {
        Vec::new()
    }
    /// The manifest `[[vgroup]]` rows of each plugin (ADR-0029), indexed like
    /// [`ScopeRunner::plugins`]. A plugin without the `structure` grant has none.
    fn vgroup_decls(&self) -> Vec<Vec<VGroupDecl>> {
        Vec::new()
    }
    /// Every `(plugin, decl index)` whose manifest `[[vgroup]]` row applies to `row`.
    fn vgroup_matches(&self, _row: &Row) -> Vec<(usize, usize)> {
        Vec::new()
    }
    /// The manifest `[[selector]]` definitions available to a plugin holding the `structure`
    /// grant (used to resolve `span` member specs).
    fn vgroup_selectors(&self) -> Vec<Vec<VSelector>> {
        Vec::new()
    }
    /// The `[[input]]` rows of each plugin (ADR-0032), indexed like [`ScopeRunner::plugins`]. A
    /// plugin without the `input-policy` grant has none. Read once when the bridge is built.
    fn inputs(&self) -> Vec<Vec<InputDecl>> {
        Vec::new()
    }
    /// Every `(plugin, watch id)` whose `[[watch]]` selector matches `row`, not only the first
    /// per plugin (`derive` is told one selector, an `[[input]]` row can name any). Default: the
    /// matches of [`ScopeRunner::watches`].
    fn input_watches(&self, row: &Row) -> Vec<(usize, u16)> {
        self.watches(row)
    }
    /// Send the jobs and wait until all replied or the deadline `t0_ns + D` when `wait`.
    /// Replies are fetched with [`ScopeRunner::poll`]. The only blocking call (bounded).
    fn interactive(&mut self, t0_ns: u64, wait: bool, jobs: Vec<Job>) -> Handoff;
    /// Send background jobs; no wait.
    fn background(&mut self, jobs: Vec<Job>);
    /// Take the replies that have arrived.
    fn poll(&mut self, out: &mut Vec<Reply>);
    /// Take the replies of the jobs the writer waited for in the handoff that just ended. The
    /// others stay queued for a later turn (they are refinements: admitting them now would spend
    /// the writer's budget on facts nobody waited for). Default: everything that arrived.
    fn poll_waited(&mut self, out: &mut Vec<Reply>) {
        self.poll(out);
    }
    /// Replies are still outstanding.
    fn outstanding(&self) -> bool;
    /// After an interactive handoff: admitting `replies` replies after the wait took `admit_ns`.
    /// The runner may use it to leave room for that cost inside the next wait (the writer's
    /// delay is bounded by `D` only if what follows the wait fits). Default: ignore.
    fn turn_done(&mut self, _admit_ns: u64, _replies: u32) {}
    /// Stop every third-party plugin in this scope: a terminal node was seen (AP-3, fail
    /// closed). Cancel or ignore their in-flight work. First-party plugins are unaffected.
    fn cancel_third_parties(&mut self) {}
}

/// The daemon's plugin runtime as the writers see it.
pub trait PluginService: Send + Sync + std::fmt::Debug {
    /// Some loaded manifest has a URL glob: documents must report their URL.
    fn wants_url(&self) -> bool;
    /// Open the plugins matching `scope`; `None` when nothing matches. `wake` must be called
    /// (non-blocking) whenever a reply is waiting, so the writer drains it in a later turn.
    fn open(
        &self,
        scope: &ScopeSpec,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Box<dyn ScopeRunner>>;
    /// The keypress-path governor shared by every writer.
    fn governor(&self) -> Arc<Governor>;
    /// True while the plugin set chosen for the open `scope` is still right for a document that
    /// now reports `url`: its origin did not change (ADR-0031 SC-1/SC-2). A scope that does not
    /// hold is closed at once and its facts retracted.
    fn scope_holds(&self, open: &ScopeSpec, url: &str) -> bool;
    /// ADR-0032 UP-3: does any loaded add-on declare a pass-key set for `scope`, active or not?
    /// The toggle writes `addon-keys-off` instead of `pin-focus` when one does.
    fn declares_pass(&self, _scope: &ScopeSpec) -> bool {
        false
    }
    /// `[plugins] synthetic` (ADR-0029 §2.7): build virtual containers in document scopes.
    /// The daemon reads the setting at startup; a service without the setting may enable it.
    fn structure_enabled(&self) -> bool {
        true
    }

    /// Apply a live `report.synthetic_structure` change (`report.synthetic_structure_toggle`,
    /// SF-8). A service that does not support live toggling leaves the default no-op (the
    /// setting then takes effect at the next scope open or restart).
    fn set_structure_enabled(&self, _on: bool) {}
}

/// The application identity a plugin scope is matched on, and whether it is verified.
///
/// `app_name` is what the application says about itself; anyone can claim any name. The
/// identity is **verified** only when the connector established the executable of the bus peer
/// from the bus credentials and `/proc` (`AppInfo::exe`: a root-owned system executable, a flatpak
/// app id or a snap name), and then that verified identity is the application name. Without it the self-reported name is used for display only and the scope is
/// unverified: the service refuses URL-scoped and third-party plugins for it.
pub fn scope_identity(app_name: &Arc<str>, exe: Option<&Arc<str>>) -> (Arc<str>, bool) {
    match exe {
        // A flatpak sandbox is named by its id but never verified: its evidence is forgeable.
        Some(e) if e.starts_with("flatpak:") => (Arc::clone(e), false),
        Some(e) if !e.is_empty() => (Arc::clone(e), true),
        Some(_) | None => (Arc::clone(app_name), false),
    }
}

/// Monotonic nanoseconds (`CLOCK_MONOTONIC`), the clock of the wait deadline.
pub fn now_ns() -> u64 {
    gorca_rt::process::monotonic_ns()
}

// ------------------------------------------------------------------------------------------
// One wait per keypress path
// ------------------------------------------------------------------------------------------

/// Decides which writer of a keypress path takes the bounded wait (ADR-0026 r4).
#[derive(Debug, Default)]
pub struct Governor {
    path_start: AtomicU64,
    /// Waits granted / refused (diagnostics).
    pub granted: AtomicU64,
    /// Waits refused because the path already waited.
    pub refused: AtomicU64,
}

impl Governor {
    /// Claim the wait for a writer turn that started at `t0_ns`. The first writer of a path
    /// gets `wait = true`; a later one within [`PATH_WINDOW_NS`] of that start gets `false`
    /// and publishes without waiting (its late facts follow as refinements).
    pub fn claim(&self, t0_ns: u64) -> bool {
        let mut cur = self.path_start.load(Ordering::Acquire);
        loop {
            if cur != 0 && t0_ns >= cur && t0_ns - cur < PATH_WINDOW_NS {
                self.refused.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            match self.path_start.compare_exchange(
                cur,
                t0_ns.max(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.granted.fetch_add(1, Ordering::Relaxed);
                    return true;
                }
                Err(now) => cur = now,
            }
        }
    }
}

// ------------------------------------------------------------------------------------------
// Fact operations the writer applies to its engine
// ------------------------------------------------------------------------------------------

/// What admission decided; the writer applies it to its `Ivm` with [`PluginSources::apply`].
#[derive(Clone, Debug)]
pub enum FactOp {
    /// Computed S1 patch.
    Patch {
        /// Node.
        node: u32,
        /// Plugin id.
        plugin: Arc<str>,
        /// Value.
        write: Write,
        /// Taint the value inherits.
        taint: TrustTier,
    },
    /// S4 inferred fact (hedged).
    Inferred {
        /// Node.
        node: u32,
        /// Plugin index.
        plugin: usize,
        /// Value.
        write: Write,
    },
    /// Retract one fact.
    Retract {
        /// Node.
        node: u32,
        /// Plugin index.
        plugin: usize,
        /// Group.
        group: Group,
        /// The fact was a patch (else inferred).
        patch: bool,
    },
    /// The plugin is masked: all its facts leave the model.
    Mask {
        /// Plugin index.
        plugin: usize,
    },
    /// The plugin may contribute again.
    Unmask {
        /// Plugin index.
        plugin: usize,
    },
    /// One advisory navigation hint or annotation with provenance (never fused into observed
    /// names/descriptions/flags; explicit chooser surfaces only).
    Hint {
        /// Node.
        node: u32,
        /// Plugin index.
        plugin: usize,
        /// Stable plugin source name.
        source: Arc<str>,
        /// Validated hint with provenance/hedging.
        entry: HintEntry,
    },
    /// Retract one hint of a plugin/source.
    HintRetract {
        /// Node.
        node: u32,
        /// Plugin index.
        plugin: usize,
        /// Stable plugin source name.
        source: Arc<str>,
        /// Hint group.
        group: HintGroup,
    },
    /// Remove every hint of a masked/closed plugin source.
    HintClear {
        /// Plugin index.
        plugin: usize,
        /// Stable plugin source name.
        source: Arc<str>,
    },
}

/// Counters of one bridge (diagnostics, tests, `explain`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BridgeStats {
    /// Jobs sent interactive / background.
    pub interactive_jobs: u64,
    /// Background jobs sent.
    pub background_jobs: u64,
    /// Replies admitted.
    pub admitted: u64,
    /// Replies dropped because the token was stale.
    pub stale_dropped: u64,
    /// Live tokens that went stale and were re-derived (PF-4).
    pub invalidated: u64,
    /// Facts admitted / dropped as unsupported.
    pub facts: u64,
    /// Facts the writer could not represent.
    pub unsupported: u64,
    /// Targets requeued after a displaced or failed job.
    pub requeued: u64,
    /// Dirty entries dropped by the cap.
    pub pending_dropped: u64,
    /// Interactive turns that waited / did not wait.
    pub waited: u64,
    /// Interactive turns that were refused the wait.
    pub no_wait: u64,
    /// Facts dropped because their node is a secret one (AC-1, SS-3).
    pub secret_dropped: u64,
    /// Facts of a third party dropped because their node is behind a frame boundary (SC-3).
    pub opaque_dropped: u64,
    /// Replies or facts of a third party dropped because the scope holds a terminal node (AP-3).
    pub terminal_dropped: u64,
    /// Role facts refused because they would turn an interactive node (link, button, field...)
    /// into a role that is not operable (ADR-0022 section 8.7: activation and focus mode rest on
    /// the node's native capabilities).
    pub downgrade_refused: u64,
    /// Hide effects admitted as S1 existence patches.
    pub hides: u64,
    /// Hide effects of an untrusted third party: advisory only, counted, not applied.
    pub hide_advisory: u64,
    /// Hide effects with an unsupported selector target: counted, never applied silently.
    pub hide_unsupported: u64,
    /// Interactive jobs sent, and replies that had arrived when the bounded wait ended.
    pub handoff_asked: u64,
    /// See `handoff_asked`.
    pub handoff_arrived: u64,
    /// Nanoseconds spent in the bounded wait, summed.
    pub handoff_waited_ns: u64,
    /// Nanoseconds spent admitting the replies after the wait, summed.
    pub handoff_drain_ns: u64,
    /// Of which taking the replies from the runner (`poll`), ns.
    pub handoff_poll_ns: u64,
    /// Plugin `setpos` facts refused as `NotAdmitted` (LP-1, ADR-0030 section 2.8).
    pub setpos_not_admitted: u64,
    /// Extent claims admitted (built: T2, or T3-trusted tainted).
    pub extents: u64,
    /// Extent claims of an untrusted third party: advisory only, counted, not applied.
    pub extent_advisory: u64,
    /// Extent claims refused by the per-plugin bound (64 live claims).
    pub extent_limit: u64,
    /// Extent claims explicitly withdrawn by an `unknown` (`open_ended = false`) effect.
    pub extent_withdrawn: u64,
    /// Virtual-action offers admitted (ADR-0028).
    pub vactions: u64,
    /// Virtual-action offers refused by the per-node bound (8 actions).
    pub vact_limit: u64,
    /// Virtual-action offers refused by a tier, target or selector check.
    pub vact_refused: u64,
    /// Virtual-container declarations admitted for construction (ADR-0029).
    pub structure_groups: u64,
    /// Container declarations of an untrusted third party: advisory only, counted, not built.
    pub structure_advisory: u64,
    /// Container declarations refused by a bound of SN-6.
    pub structure_limit: u64,
    /// Container declarations refused by a parent, role, name or selector check.
    pub structure_refused: u64,
}

struct LiveToken {
    reads: Vec<u32>,
    facts: Vec<(u32, Group, bool)>,
    /// Advisory hint claims `(node, group)` this token owns.
    hints: Vec<(u32, HintGroup)>,
    /// `(node, open_ended)` extent effects this token owns (retracted when it drops).
    extents: Vec<(u32, bool)>,
    /// Host nodes on which this token made a guest virtual-action claim.
    vact_hosts: Vec<u32>,
    /// Parent nodes on which this token made a guest virtual-container claim.
    group_parents: Vec<u32>,
}

/// A guest plugin's live virtual-container claim on one declared parent.
#[derive(Clone, Debug)]
struct GroupClaim {
    /// The target token that made the claim.
    target: u32,
    /// The declarations (member node indices are engine indices).
    groups: Vec<VGroupSpec>,
}

/// A guest plugin's live virtual-action claim on one host node.
#[derive(Clone, Debug)]
struct VActClaim {
    /// The target token that made the claim.
    target: u32,
    /// The actions offered on the host.
    actions: Vec<VAction>,
}

/// One live open-ended extent claim: its published owner and the target token that made it.
/// A stale token of the same plugin may only retire claims it still owns.
#[derive(Clone, Debug)]
struct ExtentClaim {
    owner: ExtentOwner,
    /// The target of the token that made the claim.
    target: u32,
}

/// The writer's side of the plugin port for one scope.
pub struct PluginBridge {
    runner: Box<dyn ScopeRunner>,
    gov: Arc<Governor>,
    metas: Vec<PluginMeta>,
    scope: ScopeSpec,
    /// S0 rows by node index.
    rows: Vec<Option<Row>>,
    generation: Vec<u16>,
    /// Turn of the last S0 change of each node.
    stamp: Vec<u64>,
    /// Turn of the last S0 change anywhere in the scope.
    scope_stamp: u64,
    /// Writer clock T.
    t: u64,
    /// `(plugin, watch)` matches by node.
    watched: FastMap<u32, Vec<(usize, u16)>>,
    /// Dirty nodes per plugin, coalesced (latest cause wins per node).
    pending: Vec<BTreeMap<u32, (u16, u8)>>,
    /// Jobs in flight: `(plugin, target) -> turn sent`.
    inflight: FastMap<(usize, u32), u64>,
    live: FastMap<(usize, u32), LiveToken>,
    /// Reverse index `node -> tokens that read it`.
    rev: FastMap<u32, FastSet<(usize, u32)>>,
    overflowed: FastSet<(usize, u32)>,
    masked: Vec<bool>,
    /// Which plugins are third parties (their view stops at frame boundaries).
    third_party: Vec<bool>,
    /// Nodes behind a frame boundary (SC-3): a boundary node and everything below it.
    opaque: FastSet<u32>,
    ops: Vec<FactOp>,
    last_wait_ns: u64,
    stats: BridgeStats,
    replies: Vec<Reply>,
    /// Replies taken by the last [`PluginBridge::drain`].
    drained: u32,
    /// Dirty nodes per plugin a background job may carry (adapts to the measured cost per node).
    bg_cap: Vec<usize>,
    /// Smoothed microseconds per node of a plugin's calls (0: unknown).
    node_cost_us: Vec<f64>,
    /// `[[input]]` rows per plugin (ADR-0032).
    inputs: Vec<Vec<InputDecl>>,
    /// The document root, where `on = "page"` rows apply.
    root: Option<u32>,
    /// `(plugin, watch id)` matches of the nodes some `[[input]]` row may apply to.
    in_watched: FastMap<u32, Vec<(usize, u16)>>,
    /// The resolved input policy of each node that has one.
    policies: FastMap<u32, Arc<NodePolicy>>,
    /// Nodes whose resolved policy changed since the last [`PluginBridge::take_policy_dirty`].
    policy_dirty: Vec<u32>,
    /// Live open-ended claims of each plugin on each node (RL-2).
    extent_claims: FastMap<u32, BTreeMap<usize, ExtentClaim>>,
    /// The resolved extent claim of each node that has one (the translator publishes it).
    extents: FastMap<u32, Arc<NodeExtent>>,
    /// Nodes whose resolved extent changed since the last [`PluginBridge::take_extent_dirty`].
    extent_dirty: Vec<u32>,
    /// Manifest `[[vaction]]` rows per plugin (ADR-0028 §2.7).
    vact_decls: Vec<Vec<VActionDecl>>,
    /// Manifest `[[selector]]` definitions per plugin.
    vact_selectors: Vec<Vec<VSelector>>,
    /// Nodes matched by manifest `[[vaction]]` rows: `(plugin, decl index)`.
    vact_matches: FastMap<u32, Vec<(usize, usize)>>,
    /// Guest offers of each plugin on each host node.
    guest_vacts: FastMap<u32, BTreeMap<usize, VActClaim>>,
    /// The resolved virtual actions of each node that has any (the translator publishes them).
    vacts: FastMap<u32, Arc<VActs>>,
    /// Nodes whose resolved virtual actions changed since the last [`PluginBridge::take_vact_dirty`].
    vact_dirty: Vec<u32>,
    /// Manifest `[[vgroup]]` rows per plugin (ADR-0029).
    vgroup_decls: Vec<Vec<VGroupDecl>>,
    /// Manifest selector definitions usable by each plugin's `[[vgroup]]` spans.
    vgroup_selectors: Vec<Vec<VSelector>>,
    /// Nodes matched by manifest `[[vgroup]]` rows: `(plugin, decl index)`.
    vgroup_matches: FastMap<u32, Vec<(usize, usize)>>,
    /// Guest declarations of each plugin on each parent node.
    guest_groups: FastMap<u32, BTreeMap<usize, GroupClaim>>,
    /// Declared parents whose resolved structure may have changed.
    structure_dirty: Vec<u32>,
    /// `[plugins] synthetic` (ADR-0029 §2.7): false keeps declarations but builds nothing.
    structure_enabled: bool,
    /// Container declarations the writer refused by an SN-6 bound (merged into
    /// [`BridgeStats::structure_limit`] on read).
    writer_structure_limit: AtomicU64,
    /// An application scope saw a terminal node: no third-party job runs on it (SS-5 deferred,
    /// AP-3; fail closed).
    app_has_terminal: bool,
}

impl std::fmt::Debug for PluginBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginBridge")
            .field("plugins", &self.metas.len())
            .field("live", &self.live.len())
            .field("t", &self.t)
            .finish_non_exhaustive()
    }
}

fn ix(n: u32) -> usize {
    n as usize
}

/// A declaration with the facts precedence needs.
fn cand<'a>(
    metas: &'a [PluginMeta],
    (p, d): (usize, &'a InputDecl),
) -> Option<input::Candidate<'a>> {
    let meta = metas.get(p)?;
    Some(input::Candidate {
        owner: &meta.name,
        first_party: meta.tier == PluginTier::FirstParty,
        decl: d,
    })
}

impl PluginBridge {
    /// A bridge over `runner`.
    pub fn new(runner: Box<dyn ScopeRunner>, gov: Arc<Governor>, scope: ScopeSpec) -> Self {
        let metas = runner.plugins().to_vec();
        let n = metas.len();
        let mut inputs = runner.inputs();
        inputs.resize(n, Vec::new());
        let mut vact_decls = runner.vaction_decls();
        vact_decls.resize(n, Vec::new());
        let mut vact_selectors = runner.vaction_selectors();
        vact_selectors.resize(n, Vec::new());
        let mut vgroup_decls = runner.vgroup_decls();
        vgroup_decls.resize(n, Vec::new());
        let mut vgroup_selectors = runner.vgroup_selectors();
        vgroup_selectors.resize(n, Vec::new());
        let third_party: Vec<bool> = metas
            .iter()
            .map(|m| m.tier != PluginTier::FirstParty)
            .collect();
        let app_has_terminal = scope.has_terminal && !scope.doc;
        let runner = {
            let mut r = runner;
            if app_has_terminal {
                r.cancel_third_parties();
            }
            r
        };
        Self {
            runner,
            gov,
            metas,
            scope,
            rows: Vec::new(),
            generation: Vec::new(),
            stamp: Vec::new(),
            scope_stamp: 0,
            t: 1,
            watched: FastMap::default(),
            pending: (0..n).map(|_| BTreeMap::new()).collect(),
            inflight: FastMap::default(),
            live: FastMap::default(),
            rev: FastMap::default(),
            overflowed: FastSet::default(),
            masked: vec![false; n],
            third_party,
            opaque: FastSet::default(),
            ops: Vec::new(),
            last_wait_ns: 0,
            stats: BridgeStats::default(),
            replies: Vec::new(),
            drained: 0,
            bg_cap: vec![BG_BATCH_START; n],
            node_cost_us: vec![0.0; n],
            inputs,
            root: None,
            in_watched: FastMap::default(),
            policies: FastMap::default(),
            policy_dirty: Vec::new(),
            extent_claims: FastMap::default(),
            extents: FastMap::default(),
            extent_dirty: Vec::new(),
            vact_decls,
            vact_selectors,
            vact_matches: FastMap::default(),
            guest_vacts: FastMap::default(),
            vacts: FastMap::default(),
            vact_dirty: Vec::new(),
            vgroup_decls,
            vgroup_selectors,
            vgroup_matches: FastMap::default(),
            guest_groups: FastMap::default(),
            structure_dirty: Vec::new(),
            structure_enabled: true,
            writer_structure_limit: AtomicU64::new(0),
            app_has_terminal,
        }
    }

    /// Enable or disable container building (`[plugins] synthetic`, ADR-0029 §2.7). Declarations
    /// stay admitted; with the switch off nothing resolves and no container is built.
    pub fn set_structure_enabled(&mut self, on: bool) {
        self.structure_enabled = on;
    }

    /// Whether container building is enabled.
    pub fn structure_enabled(&self) -> bool {
        self.structure_enabled
    }

    /// Some container declaration may be built in this scope.
    pub fn has_structure(&self) -> bool {
        self.structure_enabled
            && (self.vgroup_decls.iter().any(|v| !v.is_empty()) || !self.guest_groups.is_empty())
    }

    /// Parents that carry a container declaration now (manifest matches or guest claims), for
    /// the scope-closing retirement list.
    pub fn structure_parents(&self) -> Vec<u32> {
        if !self.structure_enabled {
            return Vec::new();
        }
        let mut out: Vec<u32> = self
            .vgroup_matches
            .iter()
            .filter(|(_, m)| {
                m.iter()
                    .any(|(p, _)| !self.masked.get(*p).copied().unwrap_or(true))
            })
            .map(|(n, _)| *n)
            .collect();
        for (n, m) in &self.guest_groups {
            if m.keys()
                .any(|p| !self.masked.get(*p).copied().unwrap_or(true))
            {
                out.push(*n);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Declared parents whose structure may have changed since the last call.
    pub fn take_structure_dirty(&mut self) -> Vec<u32> {
        if !self.structure_enabled {
            self.structure_dirty.clear();
            return Vec::new();
        }
        std::mem::take(&mut self.structure_dirty)
    }

    fn note_structure_dirty(&mut self, node: u32) {
        if self.structure_enabled && !self.structure_dirty.contains(&node) {
            self.structure_dirty.push(node);
        }
    }

    /// Mark every declared parent of `plugin` dirty (mask/unmask/refresh).
    fn refresh_structure_of_plugin(&mut self, plugin: usize) {
        let mut nodes: Vec<u32> = self
            .vgroup_matches
            .iter()
            .filter(|(_, m)| m.iter().any(|(p, _)| *p == plugin))
            .map(|(n, _)| *n)
            .collect();
        nodes.extend(
            self.guest_groups
                .iter()
                .filter(|(_, m)| m.contains_key(&plugin))
                .map(|(n, _)| *n),
        );
        for n in nodes {
            self.note_structure_dirty(n);
        }
    }

    /// The node `on = "page"` rows apply to (the document root).
    pub fn set_root(&mut self, root: u32) {
        if self.root == Some(root) {
            return;
        }
        let old = self.root.replace(root);
        if let Some(o) = old {
            self.refresh_policy(o);
        }
        self.refresh_policy(root);
    }

    /// The resolved input policy of `node`, if any plugin declared one for it (ADR-0032).
    pub fn policy_of(&self, node: u32) -> Option<Arc<NodePolicy>> {
        self.policies.get(&node).cloned()
    }

    /// The nodes that carry a policy now (the scope is closing).
    pub fn policy_nodes(&self) -> Vec<u32> {
        self.policies.keys().copied().collect()
    }

    /// True while some node carries a policy.
    pub fn has_policies(&self) -> bool {
        !self.policies.is_empty()
    }

    /// Nodes whose policy changed (set, changed or retired) since the last call.
    pub fn take_policy_dirty(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.policy_dirty)
    }

    /// The resolved list extent claim of `node`, if any (RL-2). The translator publishes it in
    /// the mirror node's data beside the input policy.
    pub fn extent_of(&self, node: u32) -> Option<Arc<NodeExtent>> {
        self.extents.get(&node).cloned()
    }

    /// The nodes that carry a list extent claim now (the scope is closing).
    pub fn extent_nodes(&self) -> Vec<u32> {
        self.extents.keys().copied().collect()
    }

    /// True while some node carries a list extent claim.
    pub fn has_extents(&self) -> bool {
        !self.extents.is_empty()
    }

    /// Nodes whose extent changed (set, changed or retired) since the last call.
    pub fn take_extent_dirty(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.extent_dirty)
    }

    /// The resolved virtual actions of `node` as stored (engine node keys in `Sub` targets).
    pub fn vacts_of(&self, node: u32) -> Option<Arc<VActs>> {
        self.vacts.get(&node).cloned()
    }

    /// The nodes that carry virtual actions now (the scope is closing).
    pub fn vacts_nodes(&self) -> Vec<u32> {
        self.vacts.keys().copied().collect()
    }

    /// True while some node carries virtual actions.
    pub fn has_vacts(&self) -> bool {
        !self.vacts.is_empty()
    }

    /// Nodes whose virtual actions changed (set, changed or retired) since the last call.
    pub fn take_vact_dirty(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.vact_dirty)
    }

    /// Recompute every node whose virtual actions may involve `plugin` (mask/unmask).
    fn refresh_vacts_of_plugin(&mut self, plugin: usize) {
        let mut nodes: Vec<u32> = self
            .vact_matches
            .iter()
            .filter(|(_, m)| m.iter().any(|(p, _)| *p == plugin))
            .map(|(n, _)| *n)
            .collect();
        for (n, m) in &self.guest_vacts {
            if m.contains_key(&plugin) {
                nodes.push(*n);
            }
        }
        nodes.extend(self.vacts.keys().copied());
        nodes.sort_unstable();
        nodes.dedup();
        for n in nodes {
            self.refresh_vacts(n);
        }
    }

    /// Recompute the published virtual actions of `node` (manifest rows + guest offers) and note
    /// a change.
    fn refresh_vacts(&mut self, node: u32) {
        let mut actions: Vec<VAction> = Vec::new();
        let mut owners: Vec<usize> = Vec::new();
        let row_ok = self
            .rows
            .get(ix(node))
            .and_then(Option::as_ref)
            .is_some_and(|r| !r.secret);
        if row_ok {
            let matches = self.vact_matches.get(&node).cloned().unwrap_or_default();
            for (p, di) in matches {
                if self.masked.get(p).copied().unwrap_or(true) {
                    continue;
                }
                let third = self.third_party.get(p).copied().unwrap_or(true);
                if third && (self.opaque.contains(&node) || self.app_has_terminal) {
                    continue;
                }
                let Some(decl) = self.vact_decls.get(p).and_then(|v| v.get(di)).cloned() else {
                    continue;
                };
                if let Some(mut a) = self.admit_action(p, decl.action, node, self.t) {
                    a.basis = self.t;
                    actions.push(a);
                    if !owners.contains(&p) {
                        owners.push(p);
                    }
                }
            }
            let claims = self.guest_vacts.get(&node).cloned().unwrap_or_default();
            for (p, claim) in claims {
                if self.masked.get(p).copied().unwrap_or(true) {
                    continue;
                }
                let third = self.third_party.get(p).copied().unwrap_or(true);
                if third && (self.opaque.contains(&node) || self.app_has_terminal) {
                    continue;
                }
                for mut a in claim.actions {
                    if let Some(ok) = self.admit_action(p, a.clone(), node, a.basis) {
                        a = ok;
                        actions.push(a);
                        if !owners.contains(&p) {
                            owners.push(p);
                        }
                    }
                }
            }
        }
        // At most one primary per host node, never destructive; at most 8 actions per node.
        let mut primary_seen = false;
        actions.retain(|a| {
            if a.primary {
                if primary_seen || a.kind.is_destructive() || !a.first_party() {
                    return false;
                }
                primary_seen = true;
            }
            true
        });
        // At most one virtual Checkable per host (ADR-0028 r5); keep the first declaration.
        let mut checkbox_seen = false;
        let before_checkbox = actions.len();
        actions.retain(|a| {
            if a.show != gorca_model::ShowAs::Checkbox {
                return true;
            }
            if checkbox_seen {
                return false;
            }
            checkbox_seen = true;
            true
        });
        self.stats.vact_refused += (before_checkbox - actions.len()) as u64;
        if actions.len() > 8 {
            self.stats.vact_limit += (actions.len() - 8) as u64;
            actions.truncate(8);
        }
        let mut selectors: Vec<VSelector> = Vec::new();
        for p in &owners {
            if let Some(sel) = self.vact_selectors.get(*p) {
                for s in sel {
                    if !selectors.iter().any(|x| x.id == s.id && x == s) {
                        selectors.push(s.clone());
                    }
                }
            }
        }
        let new = (!actions.is_empty()).then(|| Arc::new(VActs { actions, selectors }));
        let old = self.vacts.get(&node).cloned();
        if old == new {
            return;
        }
        match new {
            Some(n) => {
                self.vacts.insert(node, n);
            }
            None => {
                self.vacts.remove(&node);
            }
        }
        if !self.vact_dirty.contains(&node) {
            self.vact_dirty.push(node);
        }
    }

    /// Validate one action against the owner's tier and basic limits (`None`: refused).
    fn admit_action(
        &mut self,
        plugin: usize,
        mut action: VAction,
        host: u32,
        basis: u64,
    ) -> Option<VAction> {
        let third = self.third_party.get(plugin).copied().unwrap_or(true);
        if action.steps.is_empty() || action.steps.len() > gorca_model::vact::MAX_VACT_STEPS {
            self.stats.vact_refused += 1;
            return None;
        }
        if action.label.is_empty() || action.id == 0 {
            self.stats.vact_refused += 1;
            return None;
        }
        if action.kind.is_destructive() && action.primary {
            self.stats.vact_refused += 1;
            return None;
        }
        // T3 never primary, never a virtual control (ADR-0028 VA-5, r5).
        if third {
            action.primary = false;
            action.show = gorca_model::ShowAs::Attached;
        }
        // A first-party virtual checkable is Toggle/Select non-destructive only (ADR-0028 r5).
        if action.show == gorca_model::ShowAs::Checkbox
            && (!matches!(
                action.kind,
                gorca_model::VActKind::Toggle | gorca_model::VActKind::Select
            ) || action.kind.is_destructive())
        {
            self.stats.vact_refused += 1;
            return None;
        }
        // Pointer clicks are first-party only; keys need the key injector (checked at run).
        // `invoke` classes are carried to the source by `Action.GetName(i)` (G-4); an unknown
        // class fails closed here (SF-8). Aims (`centre`, `at`, `outside`) are carried to the
        // connector resolver (ADR-0028 G-2/G-3). Third-party await-node only follows invoke,
        // focus or hover (ADR-0032 §4.5). Selectors are owner-scoped (SF-4).
        let mut after_action = false;
        for step in &action.steps {
            if matches!(step, gorca_model::VActStep::Pointer(_)) && third {
                self.stats.vact_refused += 1;
                return None;
            }
            if matches!(step, gorca_model::VActStep::Activate(_)) && third {
                self.stats.vact_refused += 1;
                return None;
            }
            match step {
                gorca_model::VActStep::Invoke(_, gorca_model::ActionClass::Unknown) => {
                    self.stats.vact_refused += 1;
                    return None;
                }
                gorca_model::VActStep::Await(_) if third && !after_action => {
                    self.stats.vact_refused += 1;
                    return None;
                }
                gorca_model::VActStep::Invoke(..)
                | gorca_model::VActStep::Focus(_)
                | gorca_model::VActStep::Hover(_)
                | gorca_model::VActStep::Activate(_) => after_action = true,
                gorca_model::VActStep::ScrollIntoView(_)
                | gorca_model::VActStep::Pointer(_)
                | gorca_model::VActStep::Keys(_)
                | gorca_model::VActStep::Await(_)
                | gorca_model::VActStep::Cursor(_) => {}
            }
            if let gorca_model::VActStep::Await(a) = step {
                let ok = self.vact_selectors.get(plugin).is_some_and(|v| {
                    v.iter()
                        .any(|s| s.id == a.selector && s.owner == action.owner.id)
                });
                if !ok {
                    self.stats.vact_refused += 1;
                    return None;
                }
            }
            let targets: [Option<gorca_model::VActTarget>; 2] = match step {
                gorca_model::VActStep::Invoke(t, _)
                | gorca_model::VActStep::Focus(t)
                | gorca_model::VActStep::ScrollIntoView(t)
                | gorca_model::VActStep::Cursor(t) => [Some(*t), None],
                gorca_model::VActStep::Activate(a) => [Some(a.target), None],
                gorca_model::VActStep::Pointer(p) => [
                    Some(p.target),
                    match p.aim {
                        gorca_model::VActAim::Outside(t) => Some(t),
                        gorca_model::VActAim::Centre | gorca_model::VActAim::At { .. } => None,
                    },
                ],
                gorca_model::VActStep::Hover(h) => [
                    Some(h.target),
                    match h.aim {
                        gorca_model::VActAim::Outside(t) => Some(t),
                        gorca_model::VActAim::Centre | gorca_model::VActAim::At { .. } => None,
                    },
                ],
                gorca_model::VActStep::Keys(_) | gorca_model::VActStep::Await(_) => [None, None],
            };
            for t in targets.into_iter().flatten() {
                if let gorca_model::VActTarget::SubMatch(id) = t {
                    let ok = self.vact_selectors.get(plugin).is_some_and(|v| {
                        v.iter().any(|s| s.id == id && s.owner == action.owner.id)
                    });
                    if !ok {
                        self.stats.vact_refused += 1;
                        return None;
                    }
                }
                if let gorca_model::VActTarget::Sub(n) = t {
                    let Ok(n) = u32::try_from(n) else {
                        self.stats.vact_refused += 1;
                        return None;
                    };
                    let row = self.rows.get(ix(n)).and_then(Option::as_ref);
                    let Some(row) = row else {
                        self.stats.vact_refused += 1;
                        return None;
                    };
                    if row.secret || (third && self.opaque.contains(&n)) {
                        self.stats.vact_refused += 1;
                        return None;
                    }
                }
            }
        }
        let _ = host;
        action.basis = basis;
        Some(action)
    }

    /// Resolved actions for the translator: `SubMatch` targets are found in the host's observed
    /// subtree (depth <= 8), `Sub` targets are validated to be in it, and every `Sub` node key
    /// is mapped to the translator's neutral key (`map`: engine index -> source key). `joined`
    /// says whether an engine node has a transport key in the mirror: a synthetic RunLayer text
    /// run or a placeholder is never a pointer target, and a selector with several matches takes
    /// the first joined real node.
    pub fn vacts_resolved(
        &self,
        node: u32,
        tree: &dyn Tree,
        map: &dyn Fn(u32) -> Option<u64>,
        joined: &dyn Fn(u32) -> bool,
    ) -> Option<Arc<VActs>> {
        let acts = self.vacts.get(&node)?;
        let host_row = self.rows.get(ix(node)).and_then(Option::as_ref)?;
        if host_row.secret {
            return None;
        }
        // The host's observed subtree, depth <= 8 (ADR-0028 §2.1, VS-5).
        let mut sub: Vec<(u32, u8)> = Vec::new();
        let mut q: VecDeque<(u32, u8)> = VecDeque::new();
        let mut seen = FastSet::default();
        seen.insert(node);
        q.push_back((node, 0));
        while let Some((n, d)) = q.pop_front() {
            if d >= 8 || sub.len() >= SNAPSHOT_NODES {
                continue;
            }
            for c in tree.children(n) {
                if seen.insert(c) && self.rows.get(ix(c)).and_then(Option::as_ref).is_some() {
                    sub.push((c, d + 1));
                    q.push_back((c, d + 1));
                }
            }
        }
        let in_sub = |n: u32| sub.iter().any(|(x, _)| *x == n);
        let third = |a: &VAction| !a.first_party();
        let resolve_target = |t: gorca_model::VActTarget,
                              a: &VAction,
                              selectors: &[VSelector]|
         -> Option<gorca_model::VActTarget> {
            match t {
                gorca_model::VActTarget::Host => Some(gorca_model::VActTarget::Host),
                gorca_model::VActTarget::Awaited => Some(gorca_model::VActTarget::Awaited),
                gorca_model::VActTarget::Sub(n) => {
                    let n = u32::try_from(n).ok()?;
                    if !in_sub(n) || !joined(n) {
                        return None;
                    }
                    let row = self.rows.get(ix(n)).and_then(Option::as_ref)?;
                    if row.secret || (third(a) && self.opaque.contains(&n)) {
                        return None;
                    }
                    Some(gorca_model::VActTarget::Sub(map(n)?))
                }
                gorca_model::VActTarget::SubMatch(id) => {
                    let sel = selectors
                        .iter()
                        .find(|s| s.id == id && s.owner == a.owner.id)?;
                    for (n, _) in &sub {
                        if !joined(*n) {
                            continue;
                        }
                        let Some(row) = self.rows.get(ix(*n)).and_then(Option::as_ref) else {
                            continue;
                        };
                        if row.secret || (third(a) && self.opaque.contains(n)) {
                            continue;
                        }
                        if sel.matches(
                            row.tag.as_deref(),
                            row.class.as_deref(),
                            row.aria_role.as_deref(),
                        ) {
                            let Some(mapped) = map(*n) else {
                                continue;
                            };
                            return Some(gorca_model::VActTarget::Sub(mapped));
                        }
                    }
                    None
                }
            }
        };
        let mut actions = Vec::with_capacity(acts.actions.len());
        for a in &acts.actions {
            let mut b = a.clone();
            let mut ok = true;
            for step in &mut b.steps {
                let r = match step {
                    gorca_model::VActStep::Invoke(t, _)
                    | gorca_model::VActStep::Focus(t)
                    | gorca_model::VActStep::ScrollIntoView(t)
                    | gorca_model::VActStep::Cursor(t) => {
                        resolve_target(*t, a, &acts.selectors).map(|x| *t = x)
                    }
                    gorca_model::VActStep::Activate(act) => {
                        resolve_target(act.target, a, &acts.selectors).map(|x| act.target = x)
                    }
                    gorca_model::VActStep::Pointer(p) => {
                        resolve_target(p.target, a, &acts.selectors)
                            .map(|x| p.target = x)
                            .and_then(|()| match &mut p.aim {
                                gorca_model::VActAim::Centre | gorca_model::VActAim::At { .. } => {
                                    Some(())
                                }
                                gorca_model::VActAim::Outside(t) => {
                                    resolve_target(*t, a, &acts.selectors).map(|x| *t = x)
                                }
                            })
                    }
                    gorca_model::VActStep::Hover(h) => resolve_target(h.target, a, &acts.selectors)
                        .map(|x| h.target = x)
                        .and_then(|()| match &mut h.aim {
                            gorca_model::VActAim::Centre | gorca_model::VActAim::At { .. } => {
                                Some(())
                            }
                            gorca_model::VActAim::Outside(t) => {
                                resolve_target(*t, a, &acts.selectors).map(|x| *t = x)
                            }
                        }),
                    gorca_model::VActStep::Keys(_) | gorca_model::VActStep::Await(_) => Some(()),
                };
                if r.is_none() {
                    ok = false;
                    break;
                }
            }
            if ok {
                actions.push(b);
            }
        }
        if actions.is_empty() {
            return None;
        }
        Some(Arc::new(VActs {
            actions,
            selectors: acts.selectors.clone(),
        }))
    }

    /// Resolve the virtual containers declared on `parent` against its current observed
    /// children (ADR-0029 §2.1, SN-1..SN-7). The result is the set the writer builds: runs are
    /// resolved natively from the observed tree, checked for contiguity, secrets, frame
    /// boundaries, partial overlap and nesting depth; T3 (untrusted) declarations were counted
    /// as advisory at admission and are never built. `map` maps engine indices to neutral
    /// source keys.
    pub fn groups_for(
        &self,
        parent: u32,
        tree: &dyn Tree,
        map: &dyn Fn(u32) -> Option<u64>,
    ) -> Vec<SynthPlan> {
        struct Cand {
            plugin: usize,
            guest: bool,
            seq: usize,
            spec: VGroupSpec,
            tier: PluginTier,
        }
        if !self.structure_enabled {
            return Vec::new();
        }
        let Some(parent_row) = self.rows.get(ix(parent)).and_then(Option::as_ref) else {
            return Vec::new();
        };
        if parent_row.secret {
            return Vec::new();
        }
        let children = tree.children(parent);
        if children.len() < 2 {
            return Vec::new();
        }
        let anchor = parent_row
            .dom_id
            .as_deref()
            .map(SynthKey::anchor_hash)
            .or_else(|| map(parent))
            .unwrap_or(u64::from(parent) + 1);
        let selector_matches = |plugin: usize, sel: u16, child: u32| -> bool {
            let Some(row) = self.rows.get(ix(child)).and_then(Option::as_ref) else {
                return false;
            };
            let Some(s) = self
                .vgroup_selectors
                .get(plugin)
                .and_then(|v| v.iter().find(|s| s.id == sel))
            else {
                return false;
            };
            s.matches(
                row.tag.as_deref(),
                row.class.as_deref(),
                row.aria_role.as_deref(),
            )
        };
        let mut cands: Vec<Cand> = Vec::new();
        if let Some(ms) = self.vgroup_matches.get(&parent) {
            for &(p, di) in ms {
                if self.masked.get(p).copied().unwrap_or(true) {
                    continue;
                }
                if self.third_party.get(p).copied().unwrap_or(true)
                    && (self.opaque.contains(&parent) || self.app_has_terminal)
                {
                    continue;
                }
                let Some(decl) = self.vgroup_decls.get(p).and_then(|v| v.get(di)) else {
                    continue;
                };
                let tier = self.metas.get(p).map_or(PluginTier::Untrusted, |m| m.tier);
                if tier == PluginTier::Untrusted {
                    continue;
                }
                cands.push(Cand {
                    plugin: p,
                    guest: false,
                    seq: di,
                    spec: decl.spec.clone(),
                    tier,
                });
            }
        }
        if let Some(claims) = self.guest_groups.get(&parent) {
            for (&p, claim) in claims {
                if self.masked.get(p).copied().unwrap_or(true) {
                    continue;
                }
                if self.third_party.get(p).copied().unwrap_or(true)
                    && (self.opaque.contains(&parent) || self.app_has_terminal)
                {
                    continue;
                }
                let tier = self.metas.get(p).map_or(PluginTier::Untrusted, |m| m.tier);
                if tier == PluginTier::Untrusted {
                    continue;
                }
                for (i, spec) in claim.groups.iter().enumerate() {
                    cands.push(Cand {
                        plugin: p,
                        guest: true,
                        seq: i,
                        spec: spec.clone(),
                        tier,
                    });
                }
            }
        }
        if cands.is_empty() {
            return Vec::new();
        }
        // Deterministic order: plugin order, manifest before guest, local id, request order.
        cands.sort_by_key(|c| (c.plugin, c.guest, c.spec.group.id, c.seq));
        let member_pos = |plugin: usize, m: MemberSpec| -> Option<usize> {
            match m {
                MemberSpec::Node(idx) => children.iter().position(|c| u64::from(*c) == idx),
                MemberSpec::FirstChild => (!children.is_empty()).then_some(0),
                MemberSpec::FirstMatch(sel) => children
                    .iter()
                    .position(|c| selector_matches(plugin, sel, *c)),
                MemberSpec::LastMatch(sel) => children
                    .iter()
                    .rposition(|c| selector_matches(plugin, sel, *c)),
            }
        };
        let mut accepted: Vec<(usize, usize, SynthKey, SynthPlan)> = Vec::new();
        for c in cands {
            let g = &c.spec.group;
            if g.id == 0 {
                continue;
            }
            if g.role.requires_name() && g.name.trim().is_empty() {
                continue;
            }
            let plugin = c.plugin;
            let span = match g.span {
                SpanSpec::Range(a, b) => {
                    let (Some(ia), Some(ib)) = (member_pos(plugin, a), member_pos(plugin, b))
                    else {
                        continue;
                    };
                    if ia > ib || ib - ia + 1 > MAX_VGROUP_MEMBERS {
                        continue;
                    }
                    children[ia..=ib].to_vec()
                }
                SpanSpec::Until(a, stop) => {
                    let Some(ia) = member_pos(plugin, a) else {
                        continue;
                    };
                    let stop_pos = children
                        .iter()
                        .enumerate()
                        .skip(ia + 1)
                        .find(|(_, ch)| selector_matches(plugin, stop, **ch))
                        .map(|(i, _)| i);
                    let Some(ib) = stop_pos else {
                        continue;
                    };
                    if ib <= ia + 1 || ib - ia > MAX_VGROUP_MEMBERS {
                        continue;
                    }
                    children[ia..ib].to_vec()
                }
                SpanSpec::Set(sel) => {
                    let pos: Vec<usize> = children
                        .iter()
                        .enumerate()
                        .filter(|(_, ch)| selector_matches(plugin, sel, **ch))
                        .map(|(i, _)| i)
                        .collect();
                    if pos.len() < 2 || pos.len() > MAX_VGROUP_MEMBERS {
                        continue;
                    }
                    if pos[pos.len() - 1] - pos[0] + 1 != pos.len() {
                        // SN-1: a non-contiguous `set` is refused (`NotContiguous`).
                        continue;
                    }
                    pos.iter().map(|i| children[*i]).collect()
                }
            };
            let lo = children.iter().position(|x| *x == span[0]).unwrap_or(0);
            let hi = children
                .iter()
                .rposition(|x| *x == span[span.len() - 1])
                .unwrap_or(lo);
            // SN-4 / SC-3: no secret and no forbidden frame boundary in any member's subtree.
            let third = self.third_party.get(plugin).copied().unwrap_or(true);
            let mut seen = FastSet::default();
            let mut stack = span.clone();
            let mut refused = false;
            while let Some(n) = stack.pop() {
                if !seen.insert(n) {
                    continue;
                }
                if let Some(row) = self.rows.get(ix(n)).and_then(Option::as_ref)
                    && row.secret
                {
                    refused = true;
                    break;
                }
                if third && self.opaque.contains(&n) {
                    refused = true;
                    break;
                }
                stack.extend(tree.children(n));
            }
            if refused {
                continue;
            }
            let key = SynthKey::new(&c.spec.owner.id, anchor, g.id);
            if accepted.iter().any(|(_, _, k, _)| *k == key) {
                continue;
            }
            let mut overlap = false;
            let mut containing = 0u8;
            for (a, b, _, _) in &accepted {
                if hi < *a || lo > *b {
                    continue;
                }
                if *a == lo && *b == hi {
                    overlap = true; // exact duplicate span, refused as Overlap
                    break;
                }
                if *a <= lo && hi <= *b {
                    containing += 1;
                } else if !(lo <= *a && *b <= hi) {
                    overlap = true; // partial overlap: the later declaration is refused
                    break;
                }
            }
            if overlap {
                continue;
            }
            if containing + 1 > gorca_model::MAX_SYNTH_DEPTH {
                continue;
            }
            // Adding this container must not push a container it wraps past the depth bound.
            let mut depth_ok = true;
            for (a, b, _, _) in &accepted {
                if lo <= *a && *b <= hi && !(lo == *a && hi == *b) {
                    let d = 1
                        + accepted
                            .iter()
                            .filter(|(x, y, _, _)| *x <= *a && *b <= *y)
                            .count()
                        + 1;
                    if d > usize::from(gorca_model::MAX_SYNTH_DEPTH) {
                        depth_ok = false;
                        break;
                    }
                }
            }
            if !depth_ok {
                continue;
            }
            // The per-owner bound is per scope, across every parent: the writer enforces and
            // counts it over all resolved plans (ADR-0029 SN-6, SF-5).
            let mut src_members = Vec::with_capacity(span.len());
            let mut ok = true;
            for n in &span {
                if let Some(s) = map(*n) {
                    src_members.push(gorca_model::SrcNodeId(s));
                } else {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            let tainted = c.tier != PluginTier::FirstParty;
            let plan = SynthPlan {
                key,
                role: g.role,
                name: Arc::clone(&g.name),
                plugin: Arc::clone(&c.spec.owner.id),
                owner: Arc::clone(&c.spec.owner.name),
                tainted,
                members: src_members,
            };
            accepted.push((lo, hi, key, plan));
        }
        accepted.into_iter().map(|(_, _, _, p)| p).collect()
    }

    /// The resolved open-ended claim of `node` from the live plugin claims: first-party before a
    /// T3-trusted one, then plugin id order.
    fn extent_claim_for(&self, node: u32) -> Option<ExtentOwner> {
        let claims = self.extent_claims.get(&node)?;
        claims
            .values()
            .map(|c| &c.owner)
            .min_by(|a, b| (a.tainted, &a.owner).cmp(&(b.tainted, &b.owner)))
            .cloned()
    }

    /// Recompute the published extent of `node` and note a change.
    fn refresh_extent(&mut self, node: u32) {
        let new = self.extent_claim_for(node).map(|owner| {
            Arc::new(NodeExtent {
                open_ended: Some(owner),
                suspect: false,
            })
        });
        let old = self.extents.get(&node).cloned();
        if old == new {
            return;
        }
        match new {
            Some(n) => {
                self.extents.insert(node, n);
            }
            None => {
                self.extents.remove(&node);
            }
        }
        self.extent_dirty.push(node);
    }

    /// Drop every plugin claim on `node` (the node left, became secret or opaque).
    fn purge_extent(&mut self, node: u32) {
        let had_claim = self.extent_claims.remove(&node).is_some();
        let had = self.extents.remove(&node).is_some();
        if !had_claim && !had {
            return;
        }
        if !self.extent_dirty.contains(&node) {
            self.extent_dirty.push(node);
        }
        if had {
            tracing::debug!(target: "gorca_core::plugin_port", node, "extent claim retired");
        }
    }

    /// The policy `node` has now: the rows of the plugins that are not masked, whose selector
    /// matched it (or the page rows at the root), resolved by [`input::resolve`].
    fn policy_for(&self, node: u32) -> Option<Arc<NodePolicy>> {
        if self.inputs.iter().all(Vec::is_empty) {
            return None;
        }
        let live = |p: usize| {
            !(self.masked.get(p).copied().unwrap_or(true)
                || self.app_has_terminal && self.third_party.get(p).copied().unwrap_or(true))
        };
        let by_watch = self
            .in_watched
            .get(&node)
            .into_iter()
            .flatten()
            .filter(|(p, _)| live(*p))
            .flat_map(|(p, w)| {
                self.inputs[*p]
                    .iter()
                    .filter(move |d| d.on == InputOn::Watch(*w))
                    .map(move |d| (*p, d))
            });
        let page = (self.root == Some(node))
            .then(|| {
                self.inputs.iter().enumerate().flat_map(|(p, rows)| {
                    rows.iter()
                        .filter(|d| d.on == InputOn::Page)
                        .map(move |d| (p, d))
                })
            })
            .into_iter()
            .flatten()
            .filter(|(p, _)| live(*p));
        input::resolve(by_watch.chain(page).filter_map(|x| cand(&self.metas, x))).map(Arc::new)
    }

    /// The `[[watch]]` matches an `[[input]]` row may use for `node`: none for a secret node
    /// (AC-1) and, for a third party, none behind a frame boundary (SC-3).
    fn input_matches(&self, node: u32) -> Vec<(usize, u16)> {
        let Some(Some(row)) = self.rows.get(ix(node)) else {
            return Vec::new();
        };
        if row.secret {
            return Vec::new();
        }
        let mut m = self.runner.input_watches(row);
        if self.opaque.contains(&node) || self.app_has_terminal {
            m.retain(|(p, _)| !self.is_third(*p));
        }
        m
    }

    /// Recompute the policy of `node` and note the change.
    fn refresh_policy(&mut self, node: u32) {
        if self.inputs.iter().any(|r| !r.is_empty()) {
            let m = self.input_matches(node);
            if m.is_empty() {
                self.in_watched.remove(&node);
            } else {
                self.in_watched.insert(node, m);
            }
        }
        let new = self.policy_for(node);
        let changed = match (self.policies.get(&node), &new) {
            (None, None) => false,
            (Some(a), Some(b)) => **a != **b,
            (None, Some(_)) | (Some(_), None) => true,
        };
        if !changed {
            return;
        }
        match new {
            Some(p) => {
                self.policies.insert(node, p);
            }
            None => {
                self.policies.remove(&node);
            }
        }
        self.policy_dirty.push(node);
    }

    /// Recompute the policy of every node plugin `p` has a say in (its mask changed).
    fn refresh_policies_of(&mut self, p: usize) {
        let mut nodes: Vec<u32> = self
            .in_watched
            .iter()
            .filter(|(_, w)| w.iter().any(|(q, _)| *q == p))
            .map(|(n, _)| *n)
            .collect();
        if let Some(r) = self.root {
            nodes.push(r);
        }
        nodes.sort_unstable();
        nodes.dedup();
        for n in nodes {
            self.refresh_policy(n);
        }
    }

    /// The scope this bridge serves.
    pub fn scope(&self) -> &ScopeSpec {
        &self.scope
    }

    /// The plugins of this scope.
    pub fn metas(&self) -> &[PluginMeta] {
        &self.metas
    }

    /// Counters.
    pub fn stats(&self) -> BridgeStats {
        let mut stats = self.stats;
        stats.structure_limit = stats
            .structure_limit
            .saturating_add(self.writer_structure_limit.load(Ordering::Relaxed));
        stats
    }

    /// Count container declarations the writer refused by an SN-6 bound (per-owner or total
    /// node caps). Safe to call through a shared reference: the writer resolves plans while
    /// holding `&self`.
    pub fn note_structure_limit(&self, count: u64) {
        self.writer_structure_limit
            .fetch_add(count, Ordering::Relaxed);
    }

    /// Live tokens (tests).
    pub fn live_len(&self) -> usize {
        self.live.len()
    }

    /// Dirty nodes waiting (tests).
    pub fn pending_len(&self) -> usize {
        self.pending.iter().map(BTreeMap::len).sum()
    }

    /// Start a writer turn: the clock `T` advances. Every S0 change noted until the next call
    /// carries this turn as its stamp.
    pub fn begin_turn(&mut self) {
        self.t += 1;
    }

    /// The current writer turn.
    pub fn turn(&self) -> u64 {
        self.t
    }

    fn grow(&mut self, n: u32) {
        let need = ix(n) + 1;
        if self.rows.len() < need {
            self.rows.resize(need, None);
            self.generation.resize(need, 1);
            self.stamp.resize(need, 0);
        }
    }

    /// The stored S0 row of `node`, if any (tests and diagnostics).
    pub fn row(&self, node: u32) -> Option<&Row> {
        self.rows.get(ix(node)).and_then(Option::as_ref)
    }

    /// Mark every stored row secret: an X-5 live denylist reload marked the whole open document
    /// after rows were already sent. Each row goes through [`Self::mask_secret`], so the text is
    /// dropped, derived facts are retracted and watches/tokens are invalidated. Returns how many
    /// rows changed.
    pub fn mask_all_secret(&mut self) -> usize {
        let nodes: Vec<u32> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                let row = row.as_ref()?;
                if row.secret && row.text.is_none() {
                    return None;
                }
                u32::try_from(i).ok()
            })
            .collect();
        let mut changed = 0usize;
        for n in nodes {
            if self.mask_secret(n) {
                changed += 1;
            }
        }
        changed
    }

    /// Mark the stored row of `node` secret because the core marked the node after its row was
    /// first sent (X-5/X-6): the text is dropped, derived facts and watches are invalidated, and
    /// the node becomes absent from every plugin read. Returns true when the row changed.
    pub fn mask_secret(&mut self, node: u32) -> bool {
        let Some(Some(row)) = self.rows.get_mut(ix(node)) else {
            return false;
        };
        let mut masked = row.clone();
        masked.secret = true;
        masked.text = None;
        if *row == masked {
            return false;
        }
        self.upsert(node, masked)
    }

    /// The S0 projection of `node` is `row` (a new node or a changed one). Returns true when it
    /// changed. Stamps the node, invalidates the live tokens that read it (PF-4: their targets
    /// are re-derived) and matches the `[[watch]]` selectors.
    pub fn upsert(&mut self, node: u32, row: Row) -> bool {
        self.grow(node);
        let old = self.rows[ix(node)].clone();
        if old.as_ref() == Some(&row) {
            return false;
        }
        // AP-2: a text-only change never triggers a third-party derive.
        let text_only = old.as_ref().is_some_and(|o| {
            let mut a = o.clone();
            let mut b = row.clone();
            a.text = None;
            b.text = None;
            a == b && o.text != row.text
        });
        // A secret node (a password) is never watched and never derived (AC-1, SS-3): a re-derive
        // on every keystroke would tell a plugin the length and rhythm of what is typed.
        let secret = row.secret;
        // A terminal node in an application scope ends every third-party plugin for the scope
        // (SS-5 is deferred, 12h; AP-3; fail closed).
        if !self.scope.doc && !self.app_has_terminal && row.role == SemRole::Terminal.code() {
            self.app_has_terminal = true;
            self.end_third_parties();
        }
        let mut matches = if secret {
            Vec::new()
        } else {
            self.runner.watches(&row)
        };
        let mut vmatches = if secret {
            Vec::new()
        } else {
            self.runner.vaction_matches(&row)
        };
        let mut gmatches = if secret {
            Vec::new()
        } else {
            self.runner.vgroup_matches(&row)
        };
        let hide_third = self.opaque.contains(&node) || self.app_has_terminal;
        if hide_third {
            matches.retain(|(p, _)| !self.is_third(*p));
            vmatches.retain(|(p, _)| !self.is_third(*p));
            gmatches.retain(|(p, _)| !self.is_third(*p));
        }
        self.rows[ix(node)] = Some(row);
        // Update the watch maps before invalidating live tokens: a token that read `node`
        // re-derives its target only when `node` is still watched (R3-S1/R3-S6: a row whose
        // class/accessible-id no longer matches must not queue one more job on the old watch).
        if matches.is_empty() {
            self.watched.remove(&node);
        } else {
            self.watched.insert(node, matches.clone());
        }
        if vmatches.is_empty() {
            self.vact_matches.remove(&node);
        } else {
            self.vact_matches.insert(node, vmatches);
        }
        if gmatches.is_empty() {
            self.vgroup_matches.remove(&node);
        } else {
            self.vgroup_matches.insert(node, gmatches);
        }
        self.touch_with(node, !text_only);
        if secret {
            self.forget_target(node);
        }
        for (p, w) in matches {
            if text_only && self.third_party.get(p).copied().unwrap_or(true) {
                continue;
            }
            if self.app_has_terminal && self.third_party.get(p).copied().unwrap_or(true) {
                continue;
            }
            let first = !self.live.keys().any(|(_, t)| *t == node);
            self.mark_dirty(
                p,
                node,
                w,
                if first { cause::ATTACH } else { cause::CHANGED },
            );
        }
        // A row change on a declared parent (its class, id, children) can change any resolved
        // container; the writer re-resolves on the next pass.
        if self.vgroup_matches.contains_key(&node) || self.guest_groups.contains_key(&node) {
            self.note_structure_dirty(node);
        }
        self.refresh_vacts(node);
        self.refresh_policy(node);
        true
    }

    /// Replace the set of nodes behind a frame boundary (ADR-0031 SC-3). A third party no longer
    /// sees them: its watches on them end, its pending and live work on them is dropped and its
    /// facts retracted, and every token that read them is invalidated; a node that left the set
    /// is watched again. First-party plugins are not affected.
    pub fn set_opaque(&mut self, now: FastSet<u32>) {
        if now == self.opaque {
            return;
        }
        let entered: Vec<u32> = now.difference(&self.opaque).copied().collect();
        let left: Vec<u32> = self.opaque.difference(&now).copied().collect();
        self.opaque = now;
        let tp: Vec<usize> = (0..self.third_party.len())
            .filter(|p| self.third_party[*p])
            .collect();
        for n in entered {
            self.opaque_enter(n, &tp);
        }
        for n in left {
            self.opaque_leave(n);
        }
    }

    /// Apply an incremental opaque-set delta (SF-6): the writer updates only the nodes whose
    /// opacity changed instead of handing the bridge a whole rebuilt set each step.
    pub fn set_opaque_delta(&mut self, entered: &[u32], left: &[u32]) {
        if entered.is_empty() && left.is_empty() {
            return;
        }
        let tp: Vec<usize> = (0..self.third_party.len())
            .filter(|p| self.third_party[*p])
            .collect();
        for &n in entered {
            if self.opaque.insert(n) {
                self.opaque_enter(n, &tp);
            }
        }
        for &n in left {
            if self.opaque.remove(&n) {
                self.opaque_leave(n);
            }
        }
    }

    /// `n` entered the opaque set: end every third party's work on it.
    fn opaque_enter(&mut self, n: u32, tp: &[usize]) {
        self.touch(n);
        if let Some(w) = self.watched.get_mut(&n) {
            w.retain(|(p, _)| !tp.contains(p));
            if w.is_empty() {
                self.watched.remove(&n);
            }
        }
        // A third party's input rows and extent claims end with its watches here (SC-3).
        self.refresh_policy(n);
        if let Some(m) = self.extent_claims.get_mut(&n) {
            m.retain(|p, _| !tp.contains(p));
            if m.is_empty() {
                self.extent_claims.remove(&n);
            }
        }
        self.refresh_extent(n);
        if let Some(m) = self.vact_matches.get_mut(&n) {
            m.retain(|(p, _)| !tp.contains(p));
            if m.is_empty() {
                self.vact_matches.remove(&n);
            }
        }
        if let Some(m) = self.guest_vacts.get_mut(&n) {
            m.retain(|p, _| !tp.contains(p));
            if m.is_empty() {
                self.guest_vacts.remove(&n);
            }
        }
        self.refresh_vacts(n);
        if let Some(m) = self.vgroup_matches.get_mut(&n) {
            m.retain(|(p, _)| !tp.contains(p));
            if m.is_empty() {
                self.vgroup_matches.remove(&n);
            }
        }
        if let Some(m) = self.guest_groups.get_mut(&n) {
            m.retain(|p, _| !tp.contains(p));
            if m.is_empty() {
                self.guest_groups.remove(&n);
            }
        }
        self.note_structure_dirty(n);
        for &p in tp {
            if let Some(pend) = self.pending.get_mut(p) {
                pend.remove(&n);
            }
            self.inflight.remove(&(p, n));
            if let Some(tok) = self.drop_token((p, n)) {
                self.retract_token_facts(p, tok.facts);
                self.retract_token_hints(p, tok.hints);
            }
        }
    }

    /// `n` left the opaque set: watch it again for the plugins that see it.
    fn opaque_leave(&mut self, n: u32) {
        self.touch(n);
        let Some(Some(row)) = self.rows.get(ix(n)).cloned() else {
            return;
        };
        if row.secret {
            return;
        }
        let mut matches = self.runner.watches(&row);
        let mut vm = self.runner.vaction_matches(&row);
        let mut gm = self.runner.vgroup_matches(&row);
        if self.app_has_terminal {
            matches.retain(|(p, _)| !self.is_third(*p));
            vm.retain(|(p, _)| !self.is_third(*p));
            gm.retain(|(p, _)| !self.is_third(*p));
        }
        if matches.is_empty() {
            self.watched.remove(&n);
        } else {
            self.watched.insert(n, matches.clone());
        }
        if vm.is_empty() {
            self.vact_matches.remove(&n);
        } else {
            self.vact_matches.insert(n, vm);
        }
        if gm.is_empty() {
            self.vgroup_matches.remove(&n);
        } else {
            self.vgroup_matches.insert(n, gm);
        }
        if matches.is_empty() {
            self.refresh_vacts(n);
            self.refresh_policy(n);
            return;
        }
        if self.guest_groups.contains_key(&n) || self.vgroup_matches.contains_key(&n) {
            self.note_structure_dirty(n);
        }
        self.refresh_vacts(n);
        self.refresh_policy(n);
        for (p, w) in matches {
            self.mark_dirty(p, n, w, cause::ATTACH);
        }
    }

    /// The nodes behind a frame boundary (tests).
    pub fn opaque_len(&self) -> usize {
        self.opaque.len()
    }

    /// Drop every pending derivation and live fact whose target is `node` (it became secret).
    fn forget_target(&mut self, node: u32) {
        self.watched.remove(&node);
        self.vact_matches.remove(&node);
        self.guest_vacts.remove(&node);
        self.refresh_vacts(node);
        self.refresh_policy(node);
        self.purge_extent(node);
        self.vgroup_matches.remove(&node);
        self.guest_groups.remove(&node);
        self.note_structure_dirty(node);
        for p in &mut self.pending {
            p.remove(&node);
        }
        self.inflight.retain(|(_, t), _| *t != node);
        let own: Vec<(usize, u32)> = self
            .live
            .keys()
            .filter(|(_, t)| *t == node)
            .copied()
            .collect();
        for key in own {
            if let Some(tok) = self.drop_token(key) {
                self.retract_token_facts(key.0, tok.facts);
                self.retract_token_hints(key.0, tok.hints);
            }
        }
    }

    /// The structure below or above `node` changed (children list, parent): same effect on the
    /// tokens that read `node` as a change of its row.
    pub fn touch(&mut self, node: u32) {
        self.touch_with(node, true);
    }

    /// Mark a node changed; `allow_third` is false for an AP-2 text-only change, which never
    /// re-derives or retracts a third party's tokens.
    fn touch_with(&mut self, node: u32, allow_third: bool) {
        self.grow(node);
        self.stamp[ix(node)] = self.t;
        self.scope_stamp = self.t;
        if self.vgroup_matches.contains_key(&node) || self.guest_groups.contains_key(&node) {
            self.note_structure_dirty(node);
        }
        let mut hit: Vec<(usize, u32)> = self
            .rev
            .get(&node)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default();
        hit.extend(self.overflowed.iter().copied());
        hit.sort_unstable();
        hit.dedup();
        for key in hit {
            if !allow_third && self.third_party.get(key.0).copied().unwrap_or(true) {
                continue;
            }
            self.invalidate(key);
        }
    }

    /// Stop every third party in this scope (terminal node seen; SS-5 deferred): pending jobs
    /// dropped, watches ended, live facts retracted. First-party plugins are unaffected.
    fn end_third_parties(&mut self) {
        let third: Vec<usize> = (0..self.third_party.len())
            .filter(|p| self.third_party[*p])
            .collect();
        if third.is_empty() {
            return;
        }
        let is_third = |p: usize| third.contains(&p);
        for p in &third {
            if let Some(pend) = self.pending.get_mut(*p) {
                pend.clear();
            }
        }
        let keys: Vec<(usize, u32)> = self
            .live
            .keys()
            .filter(|(p, _)| is_third(*p))
            .copied()
            .collect();
        for key in keys {
            if let Some(tok) = self.drop_token(key) {
                self.retract_token_facts(key.0, tok.facts);
                self.retract_token_hints(key.0, tok.hints);
            }
        }
        self.inflight.retain(|(p, _), _| !is_third(*p));
        for w in self.watched.values_mut() {
            w.retain(|(p, _)| !is_third(*p));
        }
        self.watched.retain(|_, w| !w.is_empty());
        for m in self.vact_matches.values_mut() {
            m.retain(|(p, _)| !is_third(*p));
        }
        self.vact_matches.retain(|_, m| !m.is_empty());
        for m in self.vgroup_matches.values_mut() {
            m.retain(|(p, _)| !is_third(*p));
        }
        self.vgroup_matches.retain(|_, m| !m.is_empty());
        for m in self.guest_vacts.values_mut() {
            m.retain(|p, _| !is_third(*p));
        }
        self.guest_vacts.retain(|_, m| !m.is_empty());
        for m in self.guest_groups.values_mut() {
            m.retain(|p, _| !is_third(*p));
        }
        self.guest_groups.retain(|_, m| !m.is_empty());
        let mut ext_dirty: Vec<u32> = Vec::new();
        for (node, m) in &mut self.extent_claims {
            let before = m.len();
            m.retain(|p, _| !is_third(*p));
            if m.len() != before {
                ext_dirty.push(*node);
            }
        }
        self.extent_claims.retain(|_, m| !m.is_empty());
        for n in ext_dirty {
            self.refresh_extent(n);
        }
        // SF-4: third-party input policies end with the terminal latch too (IP-I6): recompute
        // every node that carried one or matched an input watch, plus the page root.
        let mut policy_nodes: Vec<u32> = self.policies.keys().copied().collect();
        policy_nodes.extend(self.in_watched.keys().copied());
        if let Some(r) = self.root {
            policy_nodes.push(r);
        }
        policy_nodes.sort_unstable();
        policy_nodes.dedup();
        for n in policy_nodes {
            self.refresh_policy(n);
        }
        self.runner.cancel_third_parties();
    }

    /// The node left the engine.
    pub fn remove(&mut self, node: u32) {
        if ix(node) < self.rows.len() {
            self.touch(node);
            self.rows[ix(node)] = None;
            self.generation[ix(node)] = self.generation[ix(node)].wrapping_add(1).max(1);
        }
        self.watched.remove(&node);
        if self.root == Some(node) {
            self.root = None;
        }
        self.refresh_policy(node);
        self.purge_extent(node);
        self.vgroup_matches.remove(&node);
        self.guest_groups.remove(&node);
        self.note_structure_dirty(node);
        for p in &mut self.pending {
            p.remove(&node);
        }
        let own: Vec<(usize, u32)> = self
            .live
            .keys()
            .filter(|(_, t)| *t == node)
            .copied()
            .collect();
        for key in own {
            self.drop_token(key);
        }
        self.inflight.retain(|(_, t), _| *t != node);
    }

    /// A plugin is a third party as the bridge sees it (unknown tiers fail closed).
    fn is_third(&self, plugin: usize) -> bool {
        self.third_party.get(plugin).copied().unwrap_or(true)
    }

    /// A third party may see and touch `node` only inside the scope and off a terminal scope.
    fn third_sees(&self, plugin: usize, node: u32) -> bool {
        !self.is_third(plugin) || (!self.app_has_terminal && !self.opaque.contains(&node))
    }

    fn mark_dirty(&mut self, plugin: usize, node: u32, watch: u16, c: u8) {
        if !self.third_sees(plugin, node) {
            return;
        }
        let Some(p) = self.pending.get_mut(plugin) else {
            return;
        };
        p.insert(node, (watch, c));
        while p.len() > MAX_PENDING {
            p.pop_first();
            self.stats.pending_dropped += 1;
        }
    }

    /// A fact of `plugin` still asserted by another live token (S-5): a token drop or
    /// replacement must not retract a computed patch another token owns.
    fn other_token_asserts(&self, plugin: usize, fact: (u32, Group, bool)) -> bool {
        self.live.iter().any(|((p, _), tok)| {
            *p == plugin && tok.facts.iter().any(|&(n, g, pf)| (n, g, pf) == fact)
        })
    }

    /// Retract the facts a dropped token owned, except those another live token of the same
    /// plugin still asserts (S-5).
    fn retract_token_facts(&mut self, plugin: usize, facts: Vec<(u32, Group, bool)>) {
        for fact @ (node, group, patch) in facts {
            if self.other_token_asserts(plugin, fact) {
                continue;
            }
            self.ops.push(FactOp::Retract {
                node,
                plugin,
                group,
                patch,
            });
        }
    }

    fn other_token_asserts_hint(&self, plugin: usize, hint: (u32, HintGroup)) -> bool {
        self.live
            .iter()
            .any(|((p, _), tok)| *p == plugin && tok.hints.contains(&hint))
    }

    /// Retract the advisory hints a dropped token owned; another token of the same plugin may
    /// still assert the same node/group.
    fn retract_token_hints(&mut self, plugin: usize, hints: Vec<(u32, HintGroup)>) {
        let Some(name) = self.metas.get(plugin).map(|m| Arc::clone(&m.name)) else {
            return;
        };
        for (node, group) in hints {
            if self.other_token_asserts_hint(plugin, (node, group)) {
                continue;
            }
            self.ops.push(FactOp::HintRetract {
                node,
                plugin,
                source: Arc::clone(&name),
                group,
            });
        }
    }

    fn drop_token(&mut self, key: (usize, u32)) -> Option<LiveToken> {
        let tok = self.live.remove(&key)?;
        for r in &tok.reads {
            if let Some(s) = self.rev.get_mut(r) {
                s.remove(&key);
                if s.is_empty() {
                    self.rev.remove(r);
                }
            }
        }
        self.overflowed.remove(&key);
        for (node, _) in &tok.extents {
            // A newer token of the same plugin may have re-claimed this node: only the claim
            // this exact token made is retired.
            let removed = self.extent_claims.get_mut(node).is_some_and(|m| {
                let owned = m.get(&key.0).is_some_and(|c| c.target == key.1);
                if owned {
                    m.remove(&key.0);
                }
                owned
            });
            if removed {
                if self.extent_claims.get(node).is_some_and(BTreeMap::is_empty) {
                    self.extent_claims.remove(node);
                }
                self.refresh_extent(*node);
            }
        }
        for host in tok.vact_hosts.clone() {
            let removed = self.guest_vacts.get_mut(&host).is_some_and(|m| {
                let owned = m.get(&key.0).is_some_and(|c| c.target == key.1);
                if owned {
                    m.remove(&key.0);
                }
                owned
            });
            if removed {
                if self.guest_vacts.get(&host).is_some_and(BTreeMap::is_empty) {
                    self.guest_vacts.remove(&host);
                }
                self.refresh_vacts(host);
            }
        }
        for parent in tok.group_parents.clone() {
            let removed = self.guest_groups.get_mut(&parent).is_some_and(|m| {
                let owned = m.get(&key.0).is_some_and(|c| c.target == key.1);
                if owned {
                    m.remove(&key.0);
                }
                owned
            });
            if removed {
                if self
                    .guest_groups
                    .get(&parent)
                    .is_some_and(BTreeMap::is_empty)
                {
                    self.guest_groups.remove(&parent);
                }
                self.note_structure_dirty(parent);
            }
        }
        Some(tok)
    }

    /// A live token read a node that changed: retract its facts and re-derive its target.
    fn invalidate(&mut self, key: (usize, u32)) {
        let Some(tok) = self.drop_token(key) else {
            return;
        };
        self.stats.invalidated += 1;
        self.retract_token_facts(key.0, tok.facts);
        self.retract_token_hints(key.0, tok.hints);
        let (watch, _) = self
            .watched
            .get(&key.1)
            .and_then(|w| w.iter().find(|(p, _)| *p == key.0))
            .map_or((0, 0), |(_, w)| (*w, 0));
        if self.watched.contains_key(&key.1) {
            self.mark_dirty(key.0, key.1, watch, cause::CHANGED);
        }
    }

    // ---- snapshots ----------------------------------------------------------------------

    fn snapshot(&self, targets: &[u32], tree: &dyn Tree, hide_opaque: bool) -> Arc<FrozenRows> {
        let mut rows =
            RowMap::with_capacity_and_hasher(32, std::hash::BuildHasherDefault::default());
        // One tree query per node: the parent and the children are read once, here.
        let add = |n: u32, rows: &mut RowMap, tree: &dyn Tree| -> bool {
            if rows.contains_key(&n) {
                return true;
            }
            let Some(Some(row)) = self.rows.get(ix(n)) else {
                return false;
            };
            if row.secret || (hide_opaque && self.opaque.contains(&n)) {
                return false;
            }
            rows.insert(
                n,
                FrozenRow {
                    row: row.clone(),
                    generation: self.generation.get(ix(n)).copied().unwrap_or(1),
                    parent: tree.parent(n),
                    children: tree.children(n),
                },
            );
            true
        };
        let mut q: VecDeque<(u32, usize)> = VecDeque::new();
        for &t in targets {
            if !add(t, &mut rows, tree) {
                continue;
            }
            // Ancestors (structure only, bounded).
            let mut cur = rows.get(&t).and_then(|r| r.parent);
            let mut up = 0;
            while let Some(p) = cur {
                if up >= SNAPSHOT_ANCESTORS || !add(p, &mut rows, tree) {
                    break;
                }
                cur = rows.get(&p).and_then(|r| r.parent);
                up += 1;
            }
            // Subtree breadth first, bounded in depth and size.
            q.clear();
            q.push_back((t, 0));
            let mut taken = 0;
            while let Some((n, d)) = q.pop_front() {
                if taken >= SNAPSHOT_NODES || d >= SNAPSHOT_DEPTH {
                    continue;
                }
                let kids = rows.get(&n).map(|r| r.children.clone()).unwrap_or_default();
                for c in kids {
                    if taken >= SNAPSHOT_NODES {
                        break;
                    }
                    if add(c, &mut rows, tree) {
                        taken += 1;
                        q.push_back((c, d + 1));
                    }
                }
            }
        }
        Arc::new(FrozenRows {
            scope: self.scope.clone(),
            rows,
        })
    }

    fn jobs_for(&mut self, per_plugin: Vec<Vec<Dirty>>, tree: &dyn Tree) -> Vec<Job> {
        let per_plugin: Vec<Vec<Dirty>> = per_plugin
            .into_iter()
            .enumerate()
            .map(|(p, mut v)| {
                v.retain(|d| self.third_sees(p, d.node));
                v
            })
            .collect();
        let targets: Vec<u32> = per_plugin
            .iter()
            .flat_map(|v| v.iter().map(|d| d.node))
            .collect();
        if targets.is_empty() {
            return Vec::new();
        }
        // Behind a frame boundary a third party sees nothing: its snapshot is built apart, only
        // when there is a boundary and a third party in the batch.
        let tp_job = |p: usize| self.third_party.get(p).copied().unwrap_or(true);
        let split = !self.opaque.is_empty()
            && per_plugin
                .iter()
                .enumerate()
                .any(|(p, v)| !v.is_empty() && tp_job(p));
        let rows = self.snapshot(&targets, tree, false);
        let rows_tp = if split {
            self.snapshot(&targets, tree, true)
        } else {
            Arc::clone(&rows)
        };
        let t = self.t;
        per_plugin
            .into_iter()
            .enumerate()
            .filter(|(_, v)| !v.is_empty())
            .map(|(plugin, nodes)| {
                for d in &nodes {
                    self.inflight.insert((plugin, d.node), t);
                }
                Job {
                    plugin,
                    t,
                    nodes,
                    rows: if self.third_party.get(plugin).copied().unwrap_or(true) {
                        Arc::clone(&rows_tp)
                    } else {
                        Arc::clone(&rows)
                    },
                }
            })
            .collect()
    }

    // ---- interactive ---------------------------------------------------------------------

    /// The focus changed (or a focus fetch landed): derive the watched nodes of the focus chain
    /// that have no live fact, wait at most once for the keypress path (the deadline is
    /// `t0_ns + 0.3 ms`, `t0_ns` the start of this writer turn), and admit what arrived.
    /// Returns true when the writer has new fact operations to apply.
    pub fn interactive(&mut self, chain: &[u32], tree: &dyn Tree, t0_ns: u64) -> bool {
        use gorca_rt::stage::{id, mark, mark_at};
        mark_at(id::W_ENTRY, 0, t0_ns);
        let mut per: Vec<Vec<Dirty>> = vec![Vec::new(); self.metas.len()];
        for &n in chain.iter().take(MAX_INTERACTIVE_NODES) {
            let Some(w) = self.watched.get(&n).cloned() else {
                continue;
            };
            for (p, watch) in w {
                if self.masked.get(p).copied().unwrap_or(true)
                    || self.live.contains_key(&(p, n))
                    || !self.third_sees(p, n)
                {
                    continue;
                }
                // Already asked about this very view: its reply will do.
                if self
                    .inflight
                    .get(&(p, n))
                    .is_some_and(|sent| *sent >= self.scope_stamp)
                {
                    continue;
                }
                if let Some(pp) = per.get_mut(p) {
                    pp.push(Dirty {
                        node: n,
                        watch,
                        cause: cause::FOCUS,
                    });
                }
                if let Some(pend) = self.pending.get_mut(p) {
                    pend.remove(&n);
                }
            }
        }
        let jobs = self.jobs_for(per, tree);
        mark(id::W_SNAP, 0);
        if jobs.is_empty() {
            return self.drain();
        }
        self.stats.interactive_jobs += jobs.len() as u64;
        let may =
            t0_ns.saturating_sub(self.last_wait_ns) >= WAIT_EVERY_NS || self.last_wait_ns == 0;
        let wait = may && self.gov.claim(t0_ns);
        if wait {
            self.last_wait_ns = t0_ns;
            self.stats.waited += 1;
        } else {
            self.stats.no_wait += 1;
        }
        mark(id::W_CLAIM, 0);
        let h = self.runner.interactive(t0_ns, wait, jobs);
        self.stats.handoff_asked += u64::from(h.asked);
        self.stats.handoff_arrived += u64::from(h.arrived);
        self.stats.handoff_waited_ns += h.waited_ns;
        let t = now_ns();
        let any = self.drain_with(true);
        let admit_ns = now_ns().saturating_sub(t);
        self.stats.handoff_drain_ns += admit_ns;
        self.runner.turn_done(admit_ns, self.drained);
        mark(id::B_ADMIT, 0);
        any
    }

    /// Send up to [`MAX_BATCH`] dirty nodes per plugin as background jobs (no wait) and admit
    /// the replies that have arrived. Called from the writer's step.
    pub fn background(&mut self, tree: &dyn Tree) -> bool {
        let mut per: Vec<Vec<Dirty>> = vec![Vec::new(); self.metas.len()];
        for (p, pend) in self.pending.iter_mut().enumerate() {
            if self.masked.get(p).copied().unwrap_or(true) {
                pend.clear();
                continue;
            }
            let cap = self.bg_cap.get(p).copied().unwrap_or(BG_BATCH_START);
            for _ in 0..cap.min(MAX_BATCH) {
                let Some((node, (watch, c))) = pend.pop_first() else {
                    break;
                };
                let third = self.third_party.get(p).copied().unwrap_or(true);
                let sees = !third || (!self.app_has_terminal && !self.opaque.contains(&node));
                if self.live.contains_key(&(p, node)) || !sees {
                    continue;
                }
                per[p].push(Dirty {
                    node,
                    watch,
                    cause: c,
                });
            }
        }
        let jobs = self.jobs_for(per, tree);
        if !jobs.is_empty() {
            self.stats.background_jobs += jobs.len() as u64;
            self.runner.background(jobs);
        }
        self.drain()
    }

    /// Admit the replies that arrived (late facts, refinements).
    pub fn drain(&mut self) -> bool {
        self.drain_with(false)
    }

    /// `drain`, taking only the replies of the jobs the handoff waited for when `waited_only`.
    fn drain_with(&mut self, waited_only: bool) -> bool {
        let mut replies = std::mem::take(&mut self.replies);
        replies.clear();
        let t = now_ns();
        if waited_only {
            self.runner.poll_waited(&mut replies);
            gorca_rt::stage::mark(gorca_rt::stage::id::B_POLL, 0);
            self.stats.handoff_poll_ns += now_ns().saturating_sub(t);
        } else {
            self.runner.poll(&mut replies);
        }
        let any = !replies.is_empty();
        self.drained = u32::try_from(replies.len()).unwrap_or(u32::MAX);
        for r in replies.drain(..) {
            self.admit(r);
        }
        self.replies = replies;
        any || !self.ops.is_empty()
    }

    /// Work is waiting: dirty nodes to send or replies outstanding.
    pub fn has_work(&self) -> bool {
        self.pending.iter().any(|p| !p.is_empty()) || self.runner.outstanding()
    }

    /// The fact operations to apply to the engine.
    pub fn take_ops(&mut self) -> Vec<FactOp> {
        std::mem::take(&mut self.ops)
    }

    fn admit(&mut self, r: Reply) {
        for tgt in &r.targets {
            if self.inflight.get(&(r.plugin, *tgt)) == Some(&r.t) {
                self.inflight.remove(&(r.plugin, *tgt));
            }
        }
        if self.app_has_terminal && self.is_third(r.plugin) {
            self.stats.terminal_dropped += 1;
            return;
        }
        match r.body {
            ReplyBody::Masked => {
                if let Some(m) = self.masked.get_mut(r.plugin) {
                    *m = true;
                }
                let keys: Vec<_> = self
                    .live
                    .keys()
                    .filter(|(p, _)| *p == r.plugin)
                    .copied()
                    .collect();
                let had_hints = self
                    .live
                    .iter()
                    .any(|((p, _), tok)| *p == r.plugin && !tok.hints.is_empty());
                for k in keys {
                    // The facts leave the model now: an unmask must not bring back stale ones.
                    if let Some(tok) = self.drop_token(k) {
                        self.retract_token_facts(r.plugin, tok.facts);
                        self.retract_token_hints(r.plugin, tok.hints);
                    }
                }
                if let Some(p) = self.pending.get_mut(r.plugin) {
                    p.clear();
                }
                // Its input policy leaves with it (IP-I6); its actions too (VA-7).
                self.refresh_policies_of(r.plugin);
                self.refresh_vacts_of_plugin(r.plugin);
                self.refresh_structure_of_plugin(r.plugin);
                self.ops.push(FactOp::Mask { plugin: r.plugin });
                if had_hints && let Some(meta) = self.metas.get(r.plugin) {
                    self.ops.push(FactOp::HintClear {
                        plugin: r.plugin,
                        source: Arc::clone(&meta.name),
                    });
                }
            }
            ReplyBody::Unmasked => {
                if let Some(m) = self.masked.get_mut(r.plugin) {
                    *m = false;
                }
                self.ops.push(FactOp::Unmask { plugin: r.plugin });
                self.refresh_policies_of(r.plugin);
                self.refresh_vacts_of_plugin(r.plugin);
                self.refresh_structure_of_plugin(r.plugin);
                // Everything watched is derived again, in the background.
                let nodes: Vec<(u32, u16)> = self
                    .watched
                    .iter()
                    .filter_map(|(n, w)| {
                        w.iter()
                            .find(|(p, _)| *p == r.plugin)
                            .map(|(_, w)| (*n, *w))
                    })
                    .collect();
                for (n, w) in nodes {
                    self.mark_dirty(r.plugin, n, w, cause::ATTACH);
                }
            }
            ReplyBody::Failed { requeue, fault } => {
                if fault {
                    // Half the work per call from now on; the nodes are tried again in smaller
                    // jobs (a plugin that keeps faulting is masked by its strikes).
                    if let Some(c) = self.bg_cap.get_mut(r.plugin) {
                        *c = (*c / 2).max(1);
                    }
                    if let Some(k) = self.node_cost_us.get_mut(r.plugin) {
                        *k = (*k * 2.0).max(BG_JOB_TARGET_US / 8.0);
                    }
                }
                if requeue || fault {
                    for tgt in r.targets {
                        if let Some((w, _)) = self
                            .watched
                            .get(&tgt)
                            .and_then(|v| v.iter().find(|(p, _)| *p == r.plugin))
                            .map(|(_, w)| (*w, 0))
                        {
                            self.stats.requeued += 1;
                            self.mark_dirty(r.plugin, tgt, w, cause::CHANGED);
                        }
                    }
                }
            }
            ReplyBody::Done {
                effects,
                hides,
                hides_unsupported,
                extents,
                vacts,
                groups,
                reads,
                overflow,
                exec_us,
            } => {
                self.learn_cost(r.plugin, exec_us, r.targets.len());
                self.admit_done(
                    r.plugin,
                    r.t,
                    &r.targets,
                    &effects,
                    &hides,
                    hides_unsupported,
                    &extents,
                    &vacts,
                    &groups,
                    reads,
                    overflow,
                );
            }
        }
    }

    /// Size the next background job of `plugin` from what a call of `nodes` targets cost.
    fn learn_cost(&mut self, plugin: usize, exec_us: u32, nodes: usize) {
        let nodes = u32::try_from(nodes).unwrap_or(u32::MAX);
        if exec_us == 0 || nodes == 0 {
            return;
        }
        let per = (f64::from(exec_us) / f64::from(nodes)).max(1.0);
        let (Some(k), Some(cap)) = (
            self.node_cost_us.get_mut(plugin),
            self.bg_cap.get_mut(plugin),
        ) else {
            return;
        };
        *k = if *k == 0.0 { per } else { 0.7 * *k + 0.3 * per };
        let fit = (BG_JOB_TARGET_US / *k).clamp(1.0, f64::from(BG_BATCH_MAX));
        // `fit` is within 1..=BG_BATCH_MAX: the conversion cannot lose anything that matters.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = fit as usize;
        *cap = n;
    }

    #[allow(clippy::too_many_arguments)] // the ReplyBody::Done fields, kept flat at the call site
    fn admit_done(
        &mut self,
        plugin: usize,
        t: u64,
        targets: &[u32],
        effects: &[FactEffect],
        hides: &[HideEffect],
        hides_unsupported: u32,
        extents: &[ExtentEffect],
        vacts: &[VActionEffect],
        groups: &[GroupEffect],
        mut reads: Vec<u32>,
        overflow: bool,
    ) {
        if self.masked.get(plugin).copied().unwrap_or(true) {
            return;
        }
        let is_third = self.is_third(plugin);
        if is_third && self.app_has_terminal {
            self.stats.terminal_dropped += 1;
            return;
        }
        // A third party's reply is admitted only for targets it still watches and may see: one
        // that left the watch set (secret, removed, opaque, terminal) is dropped. First-party
        // replies keep their existing target rules (they may target unwatched nodes).
        let targets: Vec<u32> = if is_third {
            targets
                .iter()
                .copied()
                .filter(|tgt| {
                    self.third_sees(plugin, *tgt)
                        && self
                            .watched
                            .get(tgt)
                            .is_some_and(|w| w.iter().any(|(p, _)| *p == plugin))
                })
                .collect()
        } else {
            targets.to_vec()
        };
        if is_third && targets.is_empty() {
            self.stats.stale_dropped += 1;
            return;
        }
        let targets = targets.as_slice();
        if is_third {
            reads.retain(|r| !self.opaque.contains(r));
        }
        // PF-7: stale iff a node the call read changed after the snapshot turn (the targets are
        // part of R). Zero false accepts; false rejects only by over-approximation.
        for tgt in targets {
            if !reads.contains(tgt) {
                reads.push(*tgt);
            }
        }
        let stale = if overflow {
            self.scope_stamp > t
        } else {
            reads
                .iter()
                .any(|n| self.stamp.get(ix(*n)).copied().unwrap_or(0) > t)
        };
        if stale {
            self.stats.stale_dropped += 1;
            for tgt in targets {
                if let Some(w) = self
                    .watched
                    .get(tgt)
                    .and_then(|v| v.iter().find(|(p, _)| *p == plugin))
                    .map(|(_, w)| *w)
                {
                    self.mark_dirty(plugin, *tgt, w, cause::CHANGED);
                }
            }
            return;
        }
        self.stats.admitted += 1;
        self.stats.hide_unsupported = self
            .stats
            .hide_unsupported
            .saturating_add(u64::from(hides_unsupported));
        let tier = self
            .metas
            .get(plugin)
            .map_or(PluginTier::Untrusted, |m| m.tier);
        let name = self
            .metas
            .get(plugin)
            .map_or_else(|| Arc::from(""), |m| Arc::clone(&m.name));
        // Per target: the new fact set replaces the old one (a missing fact is a retract).
        // A fact on a node that is nobody's target (a node a call read) is admitted once, by the
        // first target: the read set is the union of the batch's, so every target "owns" it.
        let mut claimed: Vec<usize> = Vec::new();
        // Collapse hide/unhide of one call per node: the last effect wins, and the token's
        // normal replacement retracts an old hide that the call no longer asserts.
        let mut hide_want: BTreeMap<u32, bool> = BTreeMap::new();
        for h in hides {
            hide_want.insert(h.node, h.hide);
        }
        let hide_items: Vec<(u32, bool)> = hide_want.into_iter().collect();
        let mut claimed_hides: Vec<bool> = vec![false; hide_items.len()];
        let mut unhide_nodes: Vec<u32> = Vec::new();
        for tgt in targets {
            let mut new_facts: Vec<(u32, Group, bool)> = Vec::new();
            let mut new_hints: Vec<(u32, HintGroup)> = Vec::new();
            for (ei, e) in effects.iter().enumerate() {
                if !owned_by(e.node, *tgt, &reads, targets) || claimed.contains(&ei) {
                    continue;
                }
                if e.node != *tgt {
                    claimed.push(ei);
                }
                if self
                    .rows
                    .get(ix(e.node))
                    .and_then(Option::as_ref)
                    .is_none_or(|r| r.secret)
                {
                    self.stats.secret_dropped += 1;
                    continue;
                }
                if self.opaque.contains(&e.node) && is_third {
                    self.stats.opaque_dropped += 1;
                    continue;
                }
                if let Some(hg) = HintGroup::from_code(e.group) {
                    if e.value.is_none() {
                        continue;
                    }
                    if e.patch {
                        self.stats.unsupported += 1;
                        continue;
                    }
                    let Some(v) = &e.value else {
                        continue;
                    };
                    let value = match (hg, v) {
                        (
                            HintGroup::NavQuicknavHint | HintGroup::NavLandmarkHint,
                            FactValue::Text(t),
                        ) => parse_nav_hint(t).map(HintValue::Nav),
                        (
                            HintGroup::DescriptionAnnotation | HintGroup::ImageAltAnnotation,
                            FactValue::Text(t),
                        ) if !t.trim().is_empty() => Some(HintValue::Text(Arc::clone(t))),
                        _ => None,
                    };
                    let Some(value) = value else {
                        self.stats.unsupported += 1;
                        continue;
                    };
                    // T3 hints are hedged; annotations always carry explicit hedging until the
                    // chooser shows attribution. Confidence is capped at Probable for T3.
                    let p_milli = match tier {
                        PluginTier::FirstParty => S4_P_MILLI,
                        PluginTier::TrustedThirdParty | PluginTier::Untrusted => {
                            gorca_model::sem::PROBABLE_MILLI
                        }
                    };
                    let confidence_low = match &value {
                        HintValue::Nav(n) => n.confidence_milli < 900,
                        HintValue::Text(_) => true,
                    };
                    let hedged = tier != PluginTier::FirstParty || confidence_low;
                    let entry = HintEntry {
                        group: hg,
                        value,
                        source: Arc::clone(&name),
                        tier: match tier {
                            PluginTier::FirstParty => TrustTier::T2FirstParty,
                            PluginTier::TrustedThirdParty | PluginTier::Untrusted => {
                                TrustTier::T3Untrusted
                            }
                        },
                        p_milli,
                        hedged,
                    };
                    self.stats.facts += 1;
                    self.ops.push(FactOp::Hint {
                        node: e.node,
                        plugin,
                        source: Arc::clone(&name),
                        entry,
                    });
                    new_hints.push((e.node, hg));
                    continue;
                }
                let Some(GroupClass::Semantic(group)) = Some(GroupCode(e.group).classify()) else {
                    self.stats.unsupported += 1;
                    continue;
                };
                // LP-1 / ADR-0030 section 2.8: a plugin never asserts positions. Refused
                // visibly (NotAdmitted(setpos), counted) instead of falling into `unsupported`.
                if group == Group::SetPos {
                    self.stats.setpos_not_admitted += 1;
                    continue;
                }
                let Some(v) = &e.value else {
                    continue;
                };
                let Some(write) = to_write(group, v) else {
                    self.stats.unsupported += 1;
                    continue;
                };
                // A role fact never makes an operable node inoperable. The one exception: a
                // button may become a heading (a title that merely opens a profile; its
                // focusable/clickable flags stay).
                if let Write::Val(Val::Role(r)) = &write
                    && !r.is_interactive()
                    && self
                        .rows
                        .get(ix(e.node))
                        .and_then(Option::as_ref)
                        .and_then(|row| SemRole::from_code(row.role))
                        .is_some_and(|native| {
                            native.is_interactive()
                                && !(native == SemRole::Button && *r == SemRole::Heading)
                        })
                {
                    self.stats.downgrade_refused += 1;
                    continue;
                }
                // Stratum by tier: only a computed patch of a first-party or user-trusted
                // plugin is S1; everything else is S4 and hedged.
                let s1 = e.patch
                    && matches!(tier, PluginTier::FirstParty | PluginTier::TrustedThirdParty);
                self.stats.facts += 1;
                if s1 {
                    let taint = match tier {
                        PluginTier::FirstParty => TrustTier::T0Core,
                        PluginTier::TrustedThirdParty | PluginTier::Untrusted => {
                            TrustTier::T3Untrusted
                        }
                    };
                    self.ops.push(FactOp::Patch {
                        node: e.node,
                        plugin: Arc::clone(&name),
                        write,
                        taint,
                    });
                } else {
                    self.ops.push(FactOp::Inferred {
                        node: e.node,
                        plugin,
                        write,
                    });
                }
                new_facts.push((e.node, group, s1));
            }
            // Explicit retracts of the call.
            for e in effects
                .iter()
                .filter(|e| e.value.is_none() && owned_by(e.node, *tgt, &reads, targets))
            {
                if let Some(hg) = HintGroup::from_code(e.group) {
                    if !new_hints.contains(&(e.node, hg)) {
                        self.ops.push(FactOp::HintRetract {
                            node: e.node,
                            plugin,
                            source: Arc::clone(&name),
                            group: hg,
                        });
                    }
                    continue;
                }
                if let Some(GroupClass::Semantic(group)) = Some(GroupCode(e.group).classify())
                    && group != Group::SetPos
                {
                    for patch in [true, false] {
                        self.ops.push(FactOp::Retract {
                            node: e.node,
                            plugin,
                            group,
                            patch,
                        });
                    }
                }
            }
            let old = self.drop_token((plugin, *tgt));
            // Existence patches (`facts.hide`): S1 for a first-party or user-trusted plugin,
            // advisory for an untrusted one (ADR-0026 CR-4). The fused flags group carries the
            // bit, merged with the observed flags by FUSE; descendants follow through the
            // translator's effective-hidden ancestor check.
            for (hi, &(hnode, hidden)) in hide_items.iter().enumerate() {
                if claimed_hides[hi] || !owned_by(hnode, *tgt, &reads, targets) {
                    continue;
                }
                claimed_hides[hi] = true;
                if !hidden {
                    unhide_nodes.push(hnode);
                    continue;
                }
                if tier == PluginTier::Untrusted {
                    self.stats.hide_advisory += 1;
                    continue;
                }
                match self.rows.get(ix(hnode)).and_then(Option::as_ref) {
                    Some(row) if !row.secret => {}
                    Some(_) => {
                        self.stats.secret_dropped += 1;
                        continue;
                    }
                    None => {
                        self.stats.unsupported += 1;
                        continue;
                    }
                }
                if self.opaque.contains(&hnode) && is_third {
                    self.stats.opaque_dropped += 1;
                    continue;
                }
                let taint = match tier {
                    PluginTier::FirstParty => TrustTier::T0Core,
                    PluginTier::TrustedThirdParty | PluginTier::Untrusted => TrustTier::T3Untrusted,
                };
                self.ops.push(FactOp::Patch {
                    node: hnode,
                    plugin: Arc::clone(&name),
                    write: Write::Val(Val::Flags(SemFlags::HIDDEN)),
                    taint,
                });
                self.stats.hides += 1;
                new_facts.push((hnode, Group::Flags, true));
            }
            if let Some(old) = old {
                for (node, hg) in old.hints {
                    if !new_hints.contains(&(node, hg))
                        && !self.other_token_asserts_hint(plugin, (node, hg))
                    {
                        self.ops.push(FactOp::HintRetract {
                            node,
                            plugin,
                            source: Arc::clone(&name),
                            group: hg,
                        });
                    }
                }
                for fact @ (node, group, patch) in old.facts {
                    if !new_facts
                        .iter()
                        .any(|(n, g, p)| *n == node && *g == group && *p == patch)
                        && !self.other_token_asserts(plugin, fact)
                    {
                        self.ops.push(FactOp::Retract {
                            node,
                            plugin,
                            group,
                            patch,
                        });
                    }
                }
            }
            for r in &reads {
                self.rev.entry(*r).or_default().insert((plugin, *tgt));
            }
            if overflow {
                self.overflowed.insert((plugin, *tgt));
            }
            self.live.insert(
                (plugin, *tgt),
                LiveToken {
                    reads: reads.clone(),
                    facts: new_facts,
                    hints: new_hints,
                    extents: Vec::new(),
                    vact_hosts: Vec::new(),
                    group_parents: Vec::new(),
                },
            );
        }
        // An explicit `unhide` retracts only this plugin's own hide, across every live token
        // (another target's token may have asserted it). A token dropped in the target loop
        // already retracted its fact above.
        if !unhide_nodes.is_empty() {
            unhide_nodes.sort_unstable();
            unhide_nodes.dedup();
            for node in unhide_nodes {
                if tier == PluginTier::Untrusted {
                    continue;
                }
                let mut had = false;
                for ((p, _), tok) in &mut self.live {
                    if *p != plugin {
                        continue;
                    }
                    let before = tok.facts.len();
                    tok.facts
                        .retain(|(n, g, patch)| !(*n == node && *g == Group::Flags && *patch));
                    if tok.facts.len() != before {
                        had = true;
                    }
                }
                if had {
                    self.ops.push(FactOp::Retract {
                        node,
                        plugin,
                        group: Group::Flags,
                        patch: true,
                    });
                }
            }
        }
        // List extent claims (ADR-0030 RL-2). Applied once per reply, after the target loop
        // dropped the previous tokens (and with them their old claims), and recorded on the
        // owning token so invalidation or a mask retracts them like facts. The same ownership
        // filter as facts applies: a reply claims a list it targeted or read.
        let third = is_third;
        for ex in extents {
            let Some(owner_target) = targets
                .iter()
                .copied()
                .find(|tgt| owned_by(ex.node, *tgt, &reads, targets))
            else {
                continue;
            };
            match self.rows.get(ix(ex.node)).and_then(Option::as_ref) {
                Some(row) if !row.secret => {}
                Some(_) => {
                    self.stats.secret_dropped += 1;
                    continue;
                }
                None => {
                    self.stats.unsupported += 1;
                    continue;
                }
            }
            if self.opaque.contains(&ex.node) && third {
                self.stats.opaque_dropped += 1;
                continue;
            }
            let extent_owner = match tier {
                PluginTier::FirstParty => ExtentOwner {
                    owner: Arc::clone(&name),
                    tainted: false,
                },
                PluginTier::TrustedThirdParty => ExtentOwner {
                    owner: Arc::clone(&name),
                    tainted: true,
                },
                // T3: advisory only, never built (ADR-0029 trust table; ADR-0030 RL-2).
                PluginTier::Untrusted => {
                    self.stats.extent_advisory += 1;
                    continue;
                }
            };
            let claim = ExtentClaim {
                owner: extent_owner,
                target: owner_target,
            };
            let applied = if ex.open_ended {
                let claims = self.extent_claims.get(&ex.node);
                let already = claims.is_some_and(|m| m.contains_key(&plugin));
                if already {
                    self.extent_claims
                        .entry(ex.node)
                        .or_default()
                        .insert(plugin, claim);
                    true
                } else {
                    let count: usize = self
                        .extent_claims
                        .values()
                        .map(|m| usize::from(m.contains_key(&plugin)))
                        .sum();
                    if count >= MAX_EXTENT_CLAIMS {
                        self.stats.extent_limit += 1;
                        false
                    } else {
                        self.extent_claims
                            .entry(ex.node)
                            .or_default()
                            .insert(plugin, claim);
                        true
                    }
                }
            } else if let Some(m) = self.extent_claims.get_mut(&ex.node) {
                let had = m.remove(&plugin).is_some();
                if m.is_empty() {
                    self.extent_claims.remove(&ex.node);
                }
                if had {
                    self.stats.extent_withdrawn += 1;
                    self.refresh_extent(ex.node);
                }
                false
            } else {
                false
            };
            if ex.open_ended && applied {
                self.stats.extents += 1;
                self.refresh_extent(ex.node);
                if let Some(tok) = self.live.get_mut(&(plugin, owner_target)) {
                    tok.extents.push((ex.node, true));
                }
            }
        }
        // Virtual actions (ADR-0028): offers and withdrawals of this call are facts of the
        // plugin's source, admitted under the same token and dropped with it. The target token
        // loop above dropped the previous claims of the targets; a reply that offers replaces
        // the claim, a withdraw with no offer removes the ids named.
        let mut offers: BTreeMap<u32, Vec<(u32, VAction)>> = BTreeMap::new();
        let mut withdraws: BTreeMap<u32, Vec<u16>> = BTreeMap::new();
        for eff in vacts {
            let (node, offer, id) = match eff {
                VActionEffect::Offer { node, action } => (*node, Some(action.clone()), None),
                VActionEffect::Withdraw { node, id } => (*node, None, Some(*id)),
            };
            let Some(owner_target) = targets
                .iter()
                .copied()
                .find(|tgt| owned_by(node, *tgt, &reads, targets))
            else {
                continue;
            };
            let row = self.rows.get(ix(node)).and_then(Option::as_ref);
            match row {
                Some(r) if !r.secret => {}
                Some(_) => {
                    self.stats.secret_dropped += 1;
                    continue;
                }
                None => {
                    self.stats.unsupported += 1;
                    continue;
                }
            }
            if third && self.opaque.contains(&node) {
                self.stats.opaque_dropped += 1;
                continue;
            }
            if let Some(mut action) = offer {
                let Some(ok) = self.admit_action(plugin, action.clone(), node, t) else {
                    continue;
                };
                action = ok;
                offers.entry(node).or_default().push((owner_target, action));
            } else if let Some(id) = id {
                withdraws.entry(node).or_default().push(id);
            }
        }
        let mut hosts: Vec<u32> = offers.keys().chain(withdraws.keys()).copied().collect();
        hosts.sort_unstable();
        hosts.dedup();
        for host in hosts {
            let mut changed = false;
            if let Some(list) = offers.get(&host) {
                let mut actions: Vec<VAction> = Vec::new();
                let mut owner_target = list.first().map_or(host, |(tgt, _)| *tgt);
                for (tgt, action) in list {
                    owner_target = *tgt;
                    if actions.iter().any(|a| a.id == action.id) {
                        continue;
                    }
                    actions.push(action.clone());
                }
                if let Some(w) = withdraws.get(&host) {
                    actions.retain(|a| !w.contains(&a.id));
                }
                if actions.len() > 8 {
                    self.stats.vact_limit += (actions.len() - 8) as u64;
                    actions.truncate(8);
                }
                self.stats.vactions += actions.len() as u64;
                if actions.is_empty() {
                    if let Some(m) = self.guest_vacts.get_mut(&host) {
                        m.remove(&plugin);
                    }
                } else {
                    self.guest_vacts.entry(host).or_default().insert(
                        plugin,
                        VActClaim {
                            target: owner_target,
                            actions,
                        },
                    );
                    if let Some(tok) = self.live.get_mut(&(plugin, owner_target))
                        && !tok.vact_hosts.contains(&host)
                    {
                        tok.vact_hosts.push(host);
                    }
                }
                changed = true;
            } else if let Some(w) = withdraws.get(&host) {
                let mut empty = false;
                if let Some(m) = self.guest_vacts.get_mut(&host)
                    && let Some(claim) = m.get_mut(&plugin)
                {
                    claim.actions.retain(|a| !w.contains(&a.id));
                    if claim.actions.is_empty() {
                        m.remove(&plugin);
                        empty = true;
                    }
                }
                if empty && self.guest_vacts.get(&host).is_some_and(BTreeMap::is_empty) {
                    self.guest_vacts.remove(&host);
                }
                changed = true;
            }
            if changed {
                self.refresh_vacts(host);
            }
        }
        // Virtual containers (ADR-0029): guest declarations and withdrawals of this call are
        // admitted under the same token and dropped with it. T3 (untrusted) declarations are
        // advisory only and never built; a T3-trusted one is built tainted.
        // Per-owner admission across every parent: manifest declarations that actually matched
        // a row in this scope (not the raw declaration count) plus guest groups on other
        // parents. The writer enforces the exact resolved bound (ADR-0029 SN-6, SF-5).
        let manifest_matched: usize = self
            .vgroup_matches
            .values()
            .flat_map(|m| m.iter())
            .filter(|(p, _)| *p == plugin)
            .count();
        let mut group_offers: BTreeMap<u32, Vec<(u32, VGroupSpec)>> = BTreeMap::new();
        let mut group_withdraws: BTreeMap<u32, Vec<u16>> = BTreeMap::new();
        for eff in groups {
            let (parent, offer, id) = match eff {
                GroupEffect::Group { parent, spec } => (*parent, Some(spec.clone()), None),
                GroupEffect::Ungroup { parent, id } => (*parent, None, Some(*id)),
            };
            let Some(owner_target) = targets
                .iter()
                .copied()
                .find(|tgt| owned_by(parent, *tgt, &reads, targets))
            else {
                continue;
            };
            match self.rows.get(ix(parent)).and_then(Option::as_ref) {
                Some(r) if !r.secret => {}
                Some(_) => {
                    self.stats.secret_dropped += 1;
                    continue;
                }
                None => {
                    self.stats.unsupported += 1;
                    continue;
                }
            }
            if third && self.opaque.contains(&parent) {
                self.stats.opaque_dropped += 1;
                continue;
            }
            if let Some(mut spec) = offer {
                if tier == PluginTier::Untrusted {
                    self.stats.structure_advisory += 1;
                    continue;
                }
                if spec.group.id == 0
                    || (spec.group.role.requires_name() && spec.group.name.trim().is_empty())
                    || spec.owner.id.is_empty()
                {
                    self.stats.structure_refused += 1;
                    continue;
                }
                if tier != PluginTier::FirstParty {
                    spec.owner.tainted = true;
                }
                group_offers
                    .entry(parent)
                    .or_default()
                    .push((owner_target, spec));
            } else if let Some(id) = id {
                group_withdraws.entry(parent).or_default().push(id);
            }
        }
        let mut group_parents: Vec<u32> = group_offers
            .keys()
            .chain(group_withdraws.keys())
            .copied()
            .collect();
        group_parents.sort_unstable();
        group_parents.dedup();
        for parent in group_parents {
            let old = self
                .guest_groups
                .get(&parent)
                .and_then(|m| m.get(&plugin))
                .cloned();
            let mut kept: Vec<VGroupSpec> =
                old.as_ref().map_or_else(Vec::new, |c| c.groups.clone());
            let mut claim_target: Option<u32> = old.as_ref().map(|c| c.target);
            let mut changed = false;
            if let Some(list) = group_offers.get(&parent) {
                let old_len = kept.len();
                let guest_total: usize = self
                    .guest_groups
                    .values()
                    .filter_map(|m| m.get(&plugin))
                    .map(|c| c.groups.len())
                    .sum::<usize>()
                    .saturating_sub(old_len);
                for (tgt, spec) in list {
                    claim_target = Some(*tgt);
                    if let Some(slot) = kept.iter_mut().find(|g| g.group.id == spec.group.id) {
                        *slot = spec.clone();
                        changed = true;
                        continue;
                    }
                    if manifest_matched + guest_total + kept.len() >= MAX_VGROUPS_PER_OWNER {
                        self.stats.structure_limit += 1;
                        continue;
                    }
                    kept.push(spec.clone());
                    self.stats.structure_groups += 1;
                    changed = true;
                }
            }
            if let Some(ids) = group_withdraws.get(&parent) {
                let before = kept.len();
                kept.retain(|g| !ids.contains(&g.group.id));
                if kept.len() != before {
                    changed = true;
                }
            }
            if changed {
                if kept.is_empty() {
                    if let Some(m) = self.guest_groups.get_mut(&parent) {
                        m.remove(&plugin);
                    }
                    if self
                        .guest_groups
                        .get(&parent)
                        .is_some_and(BTreeMap::is_empty)
                    {
                        self.guest_groups.remove(&parent);
                    }
                } else if let Some(tgt) = claim_target {
                    self.guest_groups.entry(parent).or_default().insert(
                        plugin,
                        GroupClaim {
                            target: tgt,
                            groups: kept,
                        },
                    );
                    if let Some(tok) = self.live.get_mut(&(plugin, tgt))
                        && !tok.group_parents.contains(&parent)
                    {
                        tok.group_parents.push(parent);
                    }
                }
                self.note_structure_dirty(parent);
            }
        }
    }
}

/// A fact belongs to the target's call when it names the target or a node the call read. In a
/// call with several targets the read set is the union of theirs, so a fact on one of the other
/// targets is theirs alone: counting it for every target multiplied the batch's facts by its size.
fn owned_by(node: u32, target: u32, reads: &[u32], targets: &[u32]) -> bool {
    node == target || (reads.contains(&node) && !targets.contains(&node))
}

/// A fact value as the fusion's typed write; `None` for a group or shape this slice does not
/// represent.
pub fn to_write(group: Group, v: &FactValue) -> Option<Write> {
    Some(match (group, v) {
        (g, FactValue::Absent) => Write::Absent(g),
        (Group::Name, FactValue::Text(t)) if !t.is_empty() => Write::Val(Val::Name(Arc::clone(t))),
        (Group::Description, FactValue::Text(t)) if !t.is_empty() => {
            Write::Val(Val::Description(Arc::clone(t)))
        }
        (Group::ValueText, FactValue::Text(t)) => Write::Val(Val::ValueText(Arc::clone(t))),
        (Group::Placeholder, FactValue::Text(t)) => Write::Val(Val::Placeholder(Arc::clone(t))),
        (Group::Role, FactValue::Code(c)) => Write::Val(Val::Role(SemRole::from_code(*c)?)),
        (Group::Select, FactValue::Code(c)) => {
            Write::Val(Val::Select(Select::from_code(u8::try_from(*c).ok()?)?))
        }
        (Group::Check, FactValue::Code(c)) => {
            Write::Val(Val::Check(Check::from_code(u8::try_from(*c).ok()?)?))
        }
        (Group::Level, FactValue::Number(n)) => Write::Val(Val::Level(u8::try_from(*n).ok()?)),
        _ => return None,
    })
}

// ------------------------------------------------------------------------------------------
// Applying operations to a writer's engine
// ------------------------------------------------------------------------------------------

/// Base slot of layout label source in a writer's engine (the runtime's sources start at 0x8000).
const SOURCE_SLOT_BASE: u32 = 0x4C43;
/// TTL of an S4 plugin fact; a re-derivation renews it.
const S4_TTL_MS: u64 = 600_000;
/// Confidence of an inferred plugin fact (per mille); the tier cap hedges it.
const S4_P_MILLI: u16 = 850;
const _: () = assert!(SOURCE_SLOT_BASE > 0x4C42 && SOURCE_SLOT_BASE < 0x5000);

/// The default fact-source specs of plugin runtimes without a package detail (tests, built-ins):
/// an inferred source per plugin with the policy's tier grant. A safe-mode policy yields no
/// specs, so the plugins' facts stay off.
#[must_use]
pub fn default_fact_sources(
    metas: &[PluginMeta],
    policy: GrantPolicy,
) -> Vec<Option<FactSourceSpec>> {
    metas
        .iter()
        .map(|m| {
            let tier = match m.tier {
                PluginTier::FirstParty => TrustTier::T2FirstParty,
                PluginTier::TrustedThirdParty | PluginTier::Untrusted => TrustTier::T3Untrusted,
            };
            let descriptor = SourceDescriptor {
                name: Arc::clone(&m.name),
                class: SourceClass::Inferred,
                version: (1, 0),
                anchors: AnchorKinds::NONE,
                wants: InputNeeds::NONE,
            };
            let request = GrantRequest {
                class: SourceClass::Inferred,
                tier,
                semantic_groups: all_semantic_groups(),
                evidence_groups: EvidenceMask::ALL,
                ..GrantRequest::default()
            };
            let grant = policy.extension_grant(&descriptor, &request, true)?;
            let identity = extension_identity(&m.name, &m.name, tier);
            Some(FactSourceSpec {
                descriptor,
                identity,
                grant,
            })
        })
        .collect()
}

/// A source name unique to one writer scope while preserving the plugin id's lexicographic
/// order (the `#` separator sorts below every id character). The identity inside the fact runtime
/// stays the plain plugin id, so session memory (quarantine, pause, revocation) remains shared by
/// the verified peer across scopes and reopens.
#[must_use]
pub fn scoped_source_name(id: &str, scope: Scope) -> Arc<str> {
    match scope.doc {
        Some(doc) => Arc::from(format!(
            "{id}#c{}:{}:d{doc}",
            scope.app.connector.0, scope.app.serial
        )),
        None => Arc::from(format!(
            "{id}#c{}:{}",
            scope.app.connector.0, scope.app.serial
        )),
    }
}

/// The plugin sources registered in one writer's engine, all attached through the M23-0 fact
/// runtime and admitted by its `FactPort` slices. Plugin facts never enter the engine directly:
/// `Inferred` and inferred retracts are offered on the source's port and reach the registers as
/// runtime `Admitted`/`Released`/epoch events; S1 computed patches (`FactOp::Patch`) stay
/// deterministic S1 registers (ADR-0022 §2.9).
#[derive(Debug)]
pub struct PluginSources {
    engine: FactEngine,
    scope: Scope,
    ids: Vec<Option<SourceId>>,
    names: Vec<Arc<str>>,
}

impl PluginSources {
    /// Register and attach one source per plugin that has a grant (`specs`, indexed like
    /// `metas`). A missing spec or a safe-mode/duplicate refusal leaves that plugin's slot `None`
    /// and its follow-up fact operations are dropped fail-closed.
    pub fn register(
        engine: &FactEngine,
        scope: Scope,
        metas: &[PluginMeta],
        mut specs: Vec<Option<FactSourceSpec>>,
    ) -> Self {
        specs.resize_with(metas.len(), || None);
        let mut ids = Vec::with_capacity(metas.len());
        for (i, meta) in metas.iter().enumerate() {
            let Some(mut spec) = specs.get_mut(i).and_then(Option::take) else {
                ids.push(None);
                continue;
            };
            spec.descriptor.name = scoped_source_name(&meta.name, scope);
            match engine.ensure_source(&spec.descriptor, &spec.identity) {
                Ok(source) => match engine.attach_scope(source, scope, spec.grant) {
                    Ok(()) => ids.push(Some(source)),
                    Err(e) => {
                        tracing::warn!(plugin = %meta.name, error = %e, "plugin fact source did not attach");
                        let _ = engine.release_source(source);
                        ids.push(None);
                    }
                },
                Err(e) => {
                    tracing::warn!(plugin = %meta.name, error = %e, "plugin fact source did not register");
                    ids.push(None);
                }
            }
        }
        Self {
            engine: engine.clone(),
            scope,
            ids,
            names: metas.iter().map(|m| Arc::clone(&m.name)).collect(),
        }
    }

    /// The runtime source of one plugin index, if it has a fact grant.
    #[must_use]
    pub fn source_of(&self, plugin: usize) -> Option<SourceId> {
        self.ids.get(plugin).copied().flatten()
    }

    /// Offer the plugin operations on their sources' ports; computed S1 patches and retracts go
    /// straight to the engine's deterministic patch layer. The runtime's admission lane is
    /// pumped by the writer's next `pump_facts` in the same turn.
    pub fn apply<Q: Quirks, P: PatchSource>(
        &mut self,
        ivm: &mut Ivm<Q, P>,
        index: &dyn FactNodeIndex,
        ops: Vec<FactOp>,
    ) {
        for op in ops {
            match op {
                FactOp::Patch {
                    node,
                    plugin,
                    write,
                    taint,
                } => {
                    ivm.set_computed(NodeIdx(node), &plugin, write, taint);
                }
                FactOp::Inferred {
                    node,
                    plugin,
                    write,
                } => {
                    let Some(source) = self.ids.get(plugin).copied().flatten() else {
                        continue;
                    };
                    let Some(key) = index.key_of(NodeIdx(node)) else {
                        continue;
                    };
                    let Some(value) = write_to_fact_value(&write) else {
                        continue;
                    };
                    let group = write.group().group_code();
                    self.offer_fact(source, key, group, value);
                }
                FactOp::Retract {
                    node,
                    plugin,
                    group,
                    patch,
                } => {
                    if patch {
                        if let Some(name) = self.names.get(plugin) {
                            ivm.retract_computed(NodeIdx(node), name, group);
                        }
                    } else {
                        let Some(source) = self.ids.get(plugin).copied().flatten() else {
                            continue;
                        };
                        let Some(key) = index.key_of(NodeIdx(node)) else {
                            continue;
                        };
                        self.offer_fact(source, key, group.group_code(), ModelFactValue::Retract);
                    }
                }
                FactOp::Mask { plugin } => {
                    if let Some(name) = self.names.get(plugin) {
                        ivm.clear_computed_source(name);
                    }
                    if let Some(source) = self.ids.get(plugin).copied().flatten() {
                        let _ = self.engine.privacy_pause(source, self.scope);
                    }
                }
                FactOp::Unmask { plugin } => {
                    if let Some(source) = self.ids.get(plugin).copied().flatten() {
                        // An automatic resume cannot lift a remembered quarantine/revocation.
                        let _ = self.engine.resume(source, self.scope, false);
                    }
                }
                FactOp::Hint { .. } | FactOp::HintRetract { .. } | FactOp::HintClear { .. } => {}
            }
        }
    }

    fn offer_fact(&self, source: SourceId, key: NodeKey, group: GroupCode, value: ModelFactValue) {
        let ttl = match &value {
            ModelFactValue::Retract => None,
            ModelFactValue::Absent | ModelFactValue::Value(_) => {
                Some(u32::try_from(S4_TTL_MS).unwrap_or(u32::MAX))
            }
        };
        let fact = Fact {
            subject: Subject::Node(key),
            group,
            value,
            seq: SrcSeq(self.engine.next_seq(source)),
            conf: Confidence::from_p_milli(S4_P_MILLI),
            basis: Basis::None,
            ttl_ms: ttl,
        };
        let _ = self.engine.offer(source, self.scope, fact);
    }

    /// Release every plugin source of this scope. The writer pumps the resulting `Released`
    /// events in the same turn, which removes the registrations from its engine.
    pub fn release(&mut self) {
        for slot in &mut self.ids {
            if let Some(source) = slot.take() {
                let _ = self.engine.release_source(source);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;
