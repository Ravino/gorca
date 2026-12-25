// SPDX-License-Identifier: GPL-3.0-or-later
//! Host side of the WIT 0.12 `app-module` imports.
//!
//! Every import: checks the permission first (denied = `none`/dropped and counted, not a
//! fault), verifies guest handles with the per-instance MAC, checks lengths before using a
//! value, and only buffers effects. Effects are applied by the caller after a successful return
//! (all or nothing, ADR-0019 I-3). Plugins see the non-`host` API only.

use std::sync::Arc;
use std::time::{Duration, Instant};

use wasmtime::Result;

use crate::handles::{HandleError, HandleMinter};
use crate::limits::{
    Cap, FORGERY_BUDGET, FuelGrant, MAX_EFFECT_TEXT_PER_CALL, MAX_FACTS_PER_CALL,
    MAX_FORGED_PER_CALL, MAX_OTHER_EFFECTS_PER_CALL, MAX_READ_SET, PluginLimiter, WATCHDOG_EVERY,
    WATCHDOG_FACTOR, check_len, cost,
};
use crate::trust::{Perms, TrustTier, tier_may_enter};
use crate::view::ModelView;

#[allow(
    clippy::all,
    clippy::pedantic,
    missing_docs,
    missing_debug_implementations,
    unused_qualifications
)]
pub(crate) mod bindings {
    wasmtime::component::bindgen!({
        // The host world of M18a-1: `app-module` without the `present` export, which is
        // `@unstable(feature = present-edit)` until M22b1 freezes PresIr (ADR-0026 M18a-6).
        // wasmtime's bindgen enables every unstable feature, so the world is spelled out here.
        inline: "
            package gorca:plugin-host;
            world rules-host {
                import gorca:ext/model@0.12.0;
                import gorca:ext/facts@0.12.0;
                import gorca:ext/output@0.12.0;
                import gorca:ext/actions@0.12.0;
                import gorca:ext/settings@0.12.0;
                import gorca:ext/timers@0.12.0;
                import gorca:ext/requests@0.12.0;
                import gorca:ext/diag@0.12.0;
                import gorca:ext/vactions@0.12.0;
                import gorca:ext/structure@0.12.0;
                import gorca:ext/input@0.12.0;
                export gorca:ext/rules@0.12.0;
                export gorca:ext/commands@0.12.0;
                export gorca:ext/reactor@0.12.0;
                export gorca:ext/warmup@0.12.0;
            }
        ",
        world: "rules-host",
        path: "../../wit/gorca-ext-0.12",
        // A host function that runs out of budget traps the guest.
        imports: { default: trappable },
    });
}

use bindings::gorca::ext::{
    actions, diag, facts, input, model, output, requests, settings, structure, timers, types,
    vactions, vtypes,
};

/// Longest catalog key of a message fact, most arguments, longest argument name.
const MSG_ID_MAX: usize = 64;
const MSG_ARGS_MAX: usize = 8;
const MSG_ARG_NAME_MAX: usize = 32;

/// A fact value, reduced to what admission needs (positions, grids and areas are not kept in
/// this slice).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// No value.
    Absent,
    /// Registry code.
    Code(u16),
    /// Bit set.
    Bits(u64),
    /// Number.
    Number(u32),
    /// Text.
    Text(String),
    /// Boolean.
    Truth(bool),
    /// A message of the plugin's catalog with its arguments, resolved by the writer's side
    /// when the fact is admitted.
    Msg {
        /// Catalog key.
        id: String,
        /// Named arguments.
        args: Vec<(String, String)>,
    },
    /// A list/set position (`prop-value::position`, ADR-0030). Kept so the core can refuse it
    /// visibly as `NotAdmitted(setpos)` instead of dropping it silently.
    Position {
        /// 1-based position.
        index: u32,
        /// Declared total.
        count: u32,
    },
    /// A structured value not yet decoded.
    Other,
}

/// What a fact targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A node (host-side index).
    Node(u32),
    /// A manifest selector.
    Selector(u16),
}

/// A buffered effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// `facts.assert`.
    Assert {
        /// Target.
        target: Target,
        /// Group code.
        group: u16,
        /// 0 patch, 1 inferred.
        layer: u8,
        /// Value.
        value: Value,
    },
    /// `facts.retract`.
    Retract {
        /// Target.
        target: Target,
        /// Group.
        group: u16,
    },
    /// `facts.hide` / `unhide`.
    Hide {
        /// Target.
        target: Target,
        /// True for hide.
        hide: bool,
    },
    /// `facts.category`.
    Category {
        /// Target.
        target: Target,
        /// Category.
        cat: u16,
        /// Membership.
        member: bool,
    },
    /// `output.say` (text bytes only; rendering is the presenter's).
    Say {
        /// Parts.
        parts: usize,
    },
    /// `output.cue`.
    Cue(String),
    /// A navigation/action request.
    Act(&'static str),
    /// `diag.log`.
    Log(u8, String),
    /// `structure.set-extent` (ADR-0030 RL-2): the list is open-ended (`true`) or the claim is
    /// withdrawn (`false`).
    Extent {
        /// Target node index.
        node: u32,
        /// True for `open-ended`, false for `unknown`.
        open_ended: bool,
    },
    /// `vactions.offer` (ADR-0028): a virtual action offered on a host node.
    VActionOffer {
        /// Host node index.
        node: u32,
        /// The action, with its unresolved catalog label.
        action: VActionData,
    },
    /// `vactions.withdraw` (ADR-0028): remove an owner-local action id from a host node.
    VActionWithdraw {
        /// Host node index.
        node: u32,
        /// Owner-local action id.
        id: u16,
    },
    /// `structure.group` (ADR-0029): declare a virtual container over a run of `parent`'s
    /// children.
    Group {
        /// Parent node index.
        parent: u32,
        /// The container declaration with its host-side member indices.
        group: GroupData,
    },
    /// `structure.ungroup` (ADR-0029): withdraw the container `id` on `parent`.
    Ungroup {
        /// Parent node index.
        parent: u32,
        /// Owner-local container id.
        id: u16,
    },
}

/// One end of a declared span, decoded from WIT `member-spec`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberData {
    /// A child of the parent (host-side index).
    Node(u32),
    FirstChild,
    FirstMatch(u16),
    LastMatch(u16),
}

/// The run of siblings a container groups, decoded from WIT `span`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanData {
    Range(MemberData, MemberData),
    Until(MemberData, u16),
    Set(u16),
}

/// One `structure.group` declaration as the host decoded it (label unresolved).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupData {
    pub id: u16,
    pub role: u8,
    pub name_id: String,
    pub name_args: Vec<(String, String)>,
    pub span: SpanData,
}

/// The node a virtual-action step acts on, as the host sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VTarget {
    /// The host node itself.
    Host,
    /// A node handle verified through the instance MAC.
    Sub(u32),
    /// A manifest selector id.
    SubMatch(u16),
    /// The node the last `await-node` step found.
    Awaited,
}

/// Where a pointer step aims inside its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VAim {
    Centre,
    At { x: u16, y: u16 },
    Outside(VTarget),
}

/// Logical pointer button.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VButton {
    Left,
    Middle,
    Right,
}

/// A `pointer` step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VPointer {
    pub target: VTarget,
    pub button: VButton,
    pub clicks: u8,
    pub aim: VAim,
}

/// A `hover` step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VHover {
    pub target: VTarget,
    pub aim: VAim,
}

/// One key chord.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct VChord {
    pub keysym: u32,
    pub mods: u8,
}

/// An `await-node` step.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct VAwait {
    pub selector: u16,
    pub within_ms: u16,
}

/// One step of the closed effect set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VStep {
    Invoke(VTarget, u16),
    Focus(VTarget),
    ScrollIntoView(VTarget),
    Pointer(VPointer),
    Hover(VHover),
    Keys(Vec<VChord>),
    Await(VAwait),
    Cursor(VTarget),
    Activate(VActivate),
}

/// What a decoded `activate` step asks for (WIT `activate-intent`, ADR-0040 §2.2).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ActivateIntent {
    Primary,
    DoubleClick,
    ContextMenu,
    Toggle,
    Select,
    Expand,
}

/// What a decoded `verify` spec checks (WIT `verify-kind`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VerifyKind {
    State,
    Children,
    FocusOrWindow,
    Any,
}

/// A decoded `verify-spec`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct VerifySpec {
    pub kind: VerifyKind,
    pub within_ms: u16,
}

/// A decoded `activation-step`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VActivate {
    pub target: VTarget,
    pub intent: ActivateIntent,
    pub verify: Option<VerifySpec>,
}

/// One offered virtual action (the host's decoded copy of WIT `vaction`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VActionData {
    pub id: u16,
    pub label_id: String,
    pub label_args: Vec<(String, String)>,
    pub kind: u8,
    pub primary: bool,
    pub show_button: bool,
    pub show_checkbox: bool,
    pub steps: Vec<VStep>,
}

/// Per-instance counters (diagnostics, `explain`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counters {
    /// Imports called without the permission.
    pub denied: u64,
    /// Handles with a bad tag.
    pub forged: u64,
    /// Handles with a dead generation.
    pub dead: u64,
    /// Over-cap arguments seen by the host.
    pub oversize: u64,
    /// Reads refused because the node is in a system scope and the tier is third-party.
    pub scope_denied: u64,
    /// 0.11 calls linked but not implemented by this slice (structure containers, input policy,
    /// actions.perform): dropped and counted, never a fault.
    pub unsupported: u64,
}

/// Why the host stopped a call from inside an import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kill {
    /// Host-call fuel exhausted (imports are metered against the grant).
    Budget,
    /// The wall-clock watchdog (4 x grant time) fired.
    Watchdog,
    /// Too many forged handles (per call or lifetime).
    Forgery,
}

/// Per-call state of one plugin instance.
pub struct HostState {
    /// Effective permissions.
    pub grants: Perms,
    /// Handle minter of this instance.
    pub minter: HandleMinter,
    /// The snapshot being read.
    pub view: Arc<dyn ModelView>,
    /// Memory limiter.
    pub limiter: PluginLimiter,
    /// Buffered effects of the current call.
    pub effects: Vec<Effect>,
    /// Lifetime counters.
    pub counters: Counters,
    /// Set when the call produced a malformed effect: the whole call is rejected.
    pub malformed: bool,
    /// Trust tier of the package (system-scope enforcement).
    pub tier: TrustTier,
    /// Declared `[permissions.keys] chords` as `(keysym, mods bits)` (ADR-0032 KS-1).
    pub key_chords: Vec<(u32, u8)>,
    /// Set when an import stopped the call.
    pub kill: Option<Kill>,
    /// Fuel the imports charged since the last return to the guest (applied by the call hook).
    pub pending_fuel: u64,
    /// Nodes this call read or was handed (batch, verified handles, minted results): the read
    /// set R of the revision token (ADR-0026 section 2.6.1). Capped; beyond the cap the token
    /// falls back to the scope-wide stamp (more false rejects, never a false accept).
    pub reads: Vec<u32>,
    /// More than [`MAX_READ_SET`] distinct nodes were touched.
    pub reads_overflow: bool,
    /// The deterministic WASI random stream (restarts every call; see `wasi`).
    pub stream: crate::wasi::Stream,
    host_left: u64,
    imports: u32,
    call_start: Instant,
    /// Thread CPU time at the start of the call: the watchdog counts CPU time, so a plugin
    /// thread the host descheduled is not a misbehaving plugin (the ext host learned this).
    pub(crate) cpu_start: Duration,
    pub(crate) probe_t: u64,
    pub(crate) probe_ns: u64,
    pub(crate) probe_n: u64,
    call_limit: Duration,
    forged_lifetime: u32,
    facts: usize,
    other: usize,
    text_bytes: usize,
    forged_in_call: u32,
}

impl std::fmt::Debug for HostState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostState")
            .field("grants", &self.grants)
            .field("counters", &self.counters)
            .finish_non_exhaustive()
    }
}

impl HostState {
    /// A fresh state.
    #[must_use]
    pub fn new(
        grants: Perms,
        tier: TrustTier,
        minter: HandleMinter,
        view: Arc<dyn ModelView>,
        limiter: PluginLimiter,
        key_chords: Vec<(u32, u8)>,
    ) -> Self {
        Self {
            grants,
            minter,
            view,
            limiter,
            effects: Vec::new(),
            counters: Counters::default(),
            malformed: false,
            tier,
            key_chords,
            kill: None,
            pending_fuel: 0,
            reads: Vec::new(),
            reads_overflow: false,
            stream: crate::wasi::Stream::default(),
            host_left: 0,
            imports: 0,
            call_start: Instant::now(),
            cpu_start: Duration::ZERO,
            probe_t: 0,
            probe_ns: 0,
            probe_n: 0,
            call_limit: Duration::ZERO,
            forged_lifetime: 0,
            facts: 0,
            other: 0,
            text_bytes: 0,
            forged_in_call: 0,
        }
    }

    /// Reset the per-call buffers before a guest call.
    pub fn begin_call(&mut self, view: Arc<dyn ModelView>, grant: FuelGrant) {
        self.view = view;
        self.kill = None;
        self.pending_fuel = 0;
        self.reads.clear();
        self.reads_overflow = false;
        self.stream.restart();
        self.host_left = grant.units;
        self.imports = 0;
        self.call_start = Instant::now();
        self.cpu_start = gorca_rt::sched::thread_cpu_time();
        self.call_limit = grant.wall * WATCHDOG_FACTOR;
        self.effects.clear();
        self.malformed = false;
        self.facts = 0;
        self.other = 0;
        self.text_bytes = 0;
        self.forged_in_call = 0;
        self.limiter.begin_call();
    }

    /// Record `index` in the read set (deduplicated, capped).
    pub fn note_read(&mut self, index: u32) {
        if self.reads_overflow || self.reads.contains(&index) {
            return;
        }
        if self.reads.len() >= MAX_READ_SET {
            self.reads_overflow = true;
        } else {
            self.reads.push(index);
        }
    }

    /// Charge a WASI import like any other host call (units of the host-work meter).
    pub(crate) fn charge_wasi(&mut self, units: u64) -> Result<()> {
        self.charge(units)
    }

    /// Account host work without refusing it (used where the API cannot fail); the next
    /// `charge` stops the call when the grant is spent.
    fn meter(&mut self, units: u64) {
        self.pending_fuel = self.pending_fuel.saturating_add(units);
        self.host_left = self.host_left.saturating_sub(units);
        if self.host_left == 0 && self.kill.is_none() {
            self.kill = Some(Kill::Budget);
        }
    }

    /// Charge an import **before** it does its work. The work is refused (the guest traps) when
    /// it does not fit in what is left of the call's grant, or when the watchdog fires.
    fn charge(&mut self, units: u64) -> Result<()> {
        if self.kill.is_none() && units > self.host_left {
            self.kill = Some(Kill::Budget);
        }
        if self.kill.is_none() {
            self.meter(units);
            self.imports = self.imports.wrapping_add(1);
            if self.imports.is_multiple_of(WATCHDOG_EVERY)
                && (gorca_rt::sched::thread_cpu_time().saturating_sub(self.cpu_start)
                    > self.call_limit
                    // Wall backstop, far above the CPU limit: imports never block, so a call
                    // this slow in wall time is stuck, not descheduled.
                    || self.call_start.elapsed() > self.call_limit * 50)
            {
                self.kill = Some(Kill::Watchdog);
            }
        }
        match self.kill {
            None => Ok(()),
            Some(Kill::Budget) => Err(wasmtime::Error::msg("host-call fuel exhausted")),
            Some(Kill::Watchdog) => Err(wasmtime::Error::msg("host watchdog")),
            Some(Kill::Forgery) => Err(wasmtime::Error::msg("too many forged handles")),
        }
    }

    /// A handle that did not verify. Per call 16 reject the call; the instance lifetime budget
    /// (`FORGERY_BUDGET`) ends the instance (malformed fault, strike, rebuild with a fresh key).
    fn bad_handle(&mut self, forged: bool) {
        if forged {
            self.counters.forged += 1;
            self.forged_lifetime += 1;
        } else {
            self.counters.dead += 1;
        }
        self.forged_in_call += 1;
        if self.forged_in_call >= MAX_FORGED_PER_CALL || self.forged_lifetime > FORGERY_BUDGET {
            self.malformed = true;
            self.kill = Some(Kill::Forgery);
        }
    }

    fn allowed(&mut self, p: Perms) -> bool {
        if self.grants.contains(p) {
            true
        } else {
            self.counters.denied += 1;
            false
        }
    }

    /// Verify a guest handle; a bad one reads `none`, is counted, and 16 in a call reject the
    /// call (§2.3.3).
    fn node(&mut self, h: u64) -> Option<u32> {
        self.meter(cost::HANDLE_CHECK);
        let view = Arc::clone(&self.view);
        match self.minter.verify(h, |i| view.generation(i)) {
            Ok(v) => {
                if self.scope_refused(v.index) {
                    return None;
                }
                self.note_read(v.index);
                Some(v.index)
            }
            Err(e) => {
                self.bad_handle(e == HandleError::Forged);
                None
            }
        }
    }

    /// SS-1..SS-4: a third-party tier never reads a node of a system scope.
    fn scope_refused(&mut self, index: u32) -> bool {
        match self.view.system_scope(index) {
            Some(s) if !tier_may_enter(self.tier, s) => {
                self.counters.scope_denied += 1;
                true
            }
            Some(_) | None => false,
        }
    }

    /// Mint a handle. Indices above 24 bits and system-scope nodes of third-party tiers are not
    /// mintable (a wrapped index would verify as a different node).
    fn mint(&mut self, index: u32) -> Option<u64> {
        if index >= (1 << 24) || self.scope_refused(index) {
            return None;
        }
        let g = self.view.generation(index)?;
        self.note_read(index);
        Some(self.minter.mint(index, g))
    }

    fn cap(&mut self, cap: Cap, len: usize) -> bool {
        if check_len(cap, len).is_ok() {
            true
        } else {
            self.counters.oversize += 1;
            self.malformed = true;
            false
        }
    }

    fn push_fact(&mut self, e: Effect, text: usize) {
        self.facts += 1;
        self.text_bytes += text;
        if self.facts > MAX_FACTS_PER_CALL || self.text_bytes > MAX_EFFECT_TEXT_PER_CALL {
            self.malformed = true;
            return;
        }
        self.effects.push(e);
    }

    fn push_other(&mut self, e: Effect, text: usize) {
        self.other += 1;
        self.text_bytes += text;
        if self.other > MAX_OTHER_EFFECTS_PER_CALL || self.text_bytes > MAX_EFFECT_TEXT_PER_CALL {
            self.malformed = true;
            return;
        }
        self.effects.push(e);
    }

    fn target(&mut self, t: &facts::FactTarget) -> Option<Target> {
        match t {
            facts::FactTarget::Node(h) => self.node(*h).map(Target::Node),
            // Anchors are minted by the host through `anchor-of`, which returns `none` in this
            // slice, so any anchor the guest passes is forged.
            facts::FactTarget::Anchor(_) => {
                self.bad_handle(true);
                None
            }
            facts::FactTarget::Selector(s) => Some(Target::Selector(*s)),
        }
    }
}

impl types::Host for HostState {}

impl model::Host for HostState {
    fn app(&mut self) -> Result<types::AppInfo> {
        self.charge(cost::BASE)?;
        let s = self.view.scope();
        Ok(types::AppInfo {
            name: s.name,
            engine: s.engine,
            verified: s.verified,
        })
    }
    fn doc_url(&mut self) -> Result<Option<String>> {
        self.charge(cost::BASE)?;
        Ok(self.view.scope().url)
    }
    fn focus(&mut self) -> Result<Option<u64>> {
        self.charge(cost::BASE)?;
        Ok(None)
    }
    fn cursor(&mut self) -> Result<Option<u64>> {
        self.charge(cost::BASE)?;
        Ok(None)
    }
    fn role(&mut self, n: u64) -> Result<Option<u16>> {
        self.charge(cost::BASE)?;
        Ok(self.node(n).and_then(|i| self.view.role(i)))
    }
    fn prop(&mut self, n: u64, _group: u16) -> Result<Option<types::PropValue>> {
        self.charge(cost::BASE)?;
        let _ = self.node(n);
        Ok(None)
    }
    fn name(&mut self, n: u64) -> Result<Option<String>> {
        self.charge(cost::BASE)?;
        if !self.allowed(Perms::READ_NAMES) {
            return Ok(None);
        }
        self.charge(cost::NAME_PRE)?;
        let r = self.node(n).and_then(|i| self.view.name(i));
        self.meter(
            r.as_ref()
                .map_or(0, |s| s.len() as u64 * cost::PER_TEXT_BYTE),
        );
        Ok(r)
    }
    fn states(&mut self, n: u64) -> Result<u64> {
        self.charge(cost::BASE)?;
        Ok(self.node(n).map_or(0, |i| self.view.states(i)))
    }
    fn parent(&mut self, n: u64) -> Result<Option<u64>> {
        self.charge(cost::BASE)?;
        Ok(self
            .node(n)
            .and_then(|i| self.view.parent(i))
            .and_then(|p| self.mint(p)))
    }
    fn children(&mut self, n: u64, max: u16) -> Result<Vec<u64>> {
        self.charge(cost::BASE)?;
        let max = max.min(256);
        self.charge(u64::from(max) * cost::PER_CHILD)?;
        let Some(i) = self.node(n) else {
            return Ok(Vec::new());
        };
        let kids = self.view.children(i, max);
        Ok(kids.into_iter().filter_map(|c| self.mint(c)).collect())
    }
    fn subtree(&mut self, root: u64, d: u8, m: u16) -> Result<Vec<types::ViewNode>> {
        self.charge(cost::BASE)?;
        let max_depth = d.min(8);
        let max_nodes = usize::from(m).min(256);
        self.charge(max_nodes as u64 * cost::PER_CHILD)?;
        let Some(r) = self.node(root) else {
            return Ok(Vec::new());
        };
        let names = self.grants.contains(Perms::READ_NAMES);
        let texts = self.grants.contains(Perms::READ_TEXT);
        // Breadth first from the root: (index, position of the parent in `out`, depth).
        let mut queue: std::collections::VecDeque<(u32, Option<u16>, u8)> =
            std::collections::VecDeque::new();
        queue.push_back((r, None, 0));
        let mut out: Vec<types::ViewNode> = Vec::new();
        while let Some((i, parent_pos, depth)) = queue.pop_front() {
            if out.len() >= max_nodes {
                break;
            }
            if self.scope_refused(i) {
                continue;
            }
            let Some(handle) = self.mint(i) else { continue };
            let kids = if depth < max_depth {
                self.view.children(i, 256)
            } else {
                Vec::new()
            };
            let name = if names { self.view.name(i) } else { None };
            let text = if texts {
                self.view
                    .text(i, 0, u32::try_from(Cap::Text.bytes()).unwrap_or(u32::MAX))
            } else {
                None
            };
            let bytes = name.as_ref().map_or(0, String::len) + text.as_ref().map_or(0, String::len);
            self.meter(bytes as u64 * cost::PER_TEXT_BYTE + cost::HANDLE_CHECK);
            let pos = u16::try_from(out.len()).unwrap_or(u16::MAX);
            out.push(types::ViewNode {
                node: handle,
                parent_index: parent_pos,
                depth,
                role: self.view.role(i).unwrap_or(0),
                states: self.view.states(i),
                name,
                text,
                child_count: u32::try_from(kids.len()).unwrap_or(u32::MAX),
            });
            for k in kids {
                queue.push_back((k, Some(pos), depth.saturating_add(1)));
            }
            if self.kill.is_some() {
                break;
            }
        }
        self.charge(0)?;
        Ok(out)
    }
    fn text(&mut self, n: u64, start: u32, len: u32) -> Result<Option<String>> {
        self.charge(cost::BASE)?;
        if !self.allowed(Perms::READ_TEXT) {
            return Ok(None);
        }
        let len = len.min(64 << 10);
        self.charge(u64::from(len) * cost::PER_TEXT_BYTE)?;
        Ok(self.node(n).and_then(|i| self.view.text(i, start, len)))
    }
    fn attr(&mut self, n: u64, key: String) -> Result<Option<String>> {
        self.charge(cost::BASE)?;
        if !self.allowed(Perms::READ_ATTRIBUTES) {
            return Ok(None);
        }
        if !self.cap(Cap::Key, key.len()) {
            return Ok(None);
        }
        self.charge(cost::NAME_PRE)?;
        let r = self.node(n).and_then(|i| self.view.attr(i, &key));
        self.meter(
            r.as_ref()
                .map_or(0, |s| s.len() as u64 * cost::PER_TEXT_BYTE),
        );
        Ok(r)
    }
    fn matches(&mut self, n: u64, _sel: u16) -> Result<bool> {
        self.charge(cost::BASE)?;
        let _ = self.node(n);
        Ok(false)
    }
    fn select(&mut self, root: u64, _sel: u16, _max: u16) -> Result<Vec<u64>> {
        self.charge(cost::BASE)?;
        let _ = self.node(root);
        Ok(Vec::new())
    }
    fn anchor_of(&mut self, n: u64, _kind: model::AnchorKind) -> Result<Option<u64>> {
        self.charge(cost::BASE)?;
        let _ = self.node(n);
        Ok(None)
    }
    fn prov(&mut self, n: u64, _group: u16) -> Result<Option<types::ProvInfo>> {
        self.charge(cost::BASE)?;
        let _ = self.node(n);
        Ok(None)
    }
}

fn value_of(v: &types::PropValue) -> (Value, usize) {
    match v {
        types::PropValue::Absent => (Value::Absent, 0),
        types::PropValue::Code(c) => (Value::Code(*c), 0),
        types::PropValue::Bits(b) => (Value::Bits(*b), 0),
        types::PropValue::Number(n) => (Value::Number(*n), 0),
        types::PropValue::Text(t) => (Value::Text(t.clone()), t.len()),
        types::PropValue::Message(m) => (
            Value::Msg {
                id: m.id.clone(),
                args: m.args.clone(),
            },
            m.id.len() + m.args.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>(),
        ),
        types::PropValue::Truth(b) => (Value::Truth(*b), 0),
        types::PropValue::Position(p) => (
            Value::Position {
                index: p.index,
                count: p.count,
            },
            0,
        ),
        types::PropValue::Grid(_) | types::PropValue::Area(_) => (Value::Other, 0),
    }
}

impl facts::Host for HostState {
    fn assert(
        &mut self,
        target: facts::FactTarget,
        group: u16,
        value: types::PropValue,
        at: facts::Layer,
        _conf: u16,
        _ttl_ms: Option<u32>,
    ) -> Result<()> {
        if !self.allowed(Perms::CONTRIBUTE_FACTS) {
            return Ok(());
        }
        if let types::PropValue::Text(t) = &value
            && !self.cap(Cap::Text, t.len())
        {
            return Ok(());
        }
        if let types::PropValue::Message(m) = &value {
            let ok = m.id.len() <= MSG_ID_MAX
                && m.args.len() <= MSG_ARGS_MAX
                && m.args
                    .iter()
                    .all(|(k, v)| k.len() <= MSG_ARG_NAME_MAX && v.len() <= Cap::Text.bytes());
            if !ok {
                self.counters.oversize += 1;
                self.malformed = true;
                return Ok(());
            }
        }
        let Some(target) = self.target(&target) else {
            return Ok(());
        };
        let (value, tl) = value_of(&value);
        let layer = match at {
            facts::Layer::Patch => 0,
            facts::Layer::Inferred => 1,
        };
        self.push_fact(
            Effect::Assert {
                target,
                group,
                layer,
                value,
            },
            tl,
        );
        Ok(())
    }
    fn retract(&mut self, target: facts::FactTarget, group: u16, _at: facts::Layer) -> Result<()> {
        self.charge(cost::BASE)?;
        if self.allowed(Perms::CONTRIBUTE_FACTS)
            && let Some(target) = self.target(&target)
        {
            self.push_fact(Effect::Retract { target, group }, 0);
        }
        Ok(())
    }
    fn hide(&mut self, target: facts::FactTarget) -> Result<()> {
        self.charge(cost::BASE)?;
        if self.allowed(Perms::CONTRIBUTE_FACTS)
            && let Some(target) = self.target(&target)
        {
            self.push_fact(Effect::Hide { target, hide: true }, 0);
        }
        Ok(())
    }
    fn unhide(&mut self, target: facts::FactTarget) -> Result<()> {
        self.charge(cost::BASE)?;
        if self.allowed(Perms::CONTRIBUTE_FACTS)
            && let Some(target) = self.target(&target)
        {
            self.push_fact(
                Effect::Hide {
                    target,
                    hide: false,
                },
                0,
            );
        }
        Ok(())
    }
    fn category(&mut self, target: facts::FactTarget, cat: u16, member: bool) -> Result<()> {
        self.charge(cost::BASE)?;
        if self.allowed(Perms::CONTRIBUTE_FACTS)
            && let Some(target) = self.target(&target)
        {
            self.push_fact(
                Effect::Category {
                    target,
                    cat,
                    member,
                },
                0,
            );
        }
        Ok(())
    }
}

impl output::Host for HostState {
    fn say(&mut self, parts: Vec<output::Part>, _u: output::Urgency) -> Result<()> {
        self.charge(cost::BASE)?;
        if !self.allowed(Perms::SPEAK) {
            return Ok(());
        }
        if parts.len() > 16 {
            self.malformed = true;
            return Ok(());
        }
        let mut bytes = 0;
        for p in &parts {
            if let output::Part::Text(types::Text::Literal(s)) = p {
                if !self.cap(Cap::Text, s.len()) {
                    return Ok(());
                }
                bytes += s.len();
            }
        }
        self.push_other(Effect::Say { parts: parts.len() }, bytes);
        Ok(())
    }
    fn cue(&mut self, name: String) -> Result<()> {
        self.charge(cost::BASE)?;
        if self.allowed(Perms::SPEAK) && self.cap(Cap::Key, name.len()) {
            let n = name.len();
            self.push_other(Effect::Cue(name), n);
        }
        Ok(())
    }
}

impl actions::Host for HostState {
    // AC-3: acting needs a user. `derive` never acts; the R lane (later slice) enables these
    // while a command of the plugin is in flight. Here they are permission-checked and dropped.
    fn perform(&mut self, n: u64, steps: Vec<vtypes::Step>) -> Result<()> {
        self.charge(cost::BASE)?;
        let _ = self.node(n);
        if steps.is_empty() || steps.len() > MAX_OTHER_EFFECTS_PER_CALL {
            self.malformed = true;
            return Ok(());
        }
        if self.allowed(Perms::ACT) {
            // VA-1 is not wired in this slice: linked and counted, nothing happens.
            self.counters.unsupported += 1;
        }
        Ok(())
    }
    fn move_cursor(&mut self, n: u64) -> Result<()> {
        self.charge(cost::BASE)?;
        let _ = self.node(n);
        let _ = self.allowed(Perms::NAVIGATE);
        Ok(())
    }
    fn request_mode(&mut self, _m: actions::Mode) -> Result<()> {
        self.charge(cost::BASE)?;
        let _ = self.allowed(Perms::NAVIGATE);
        Ok(())
    }
    fn pass_key(&mut self) -> Result<()> {
        self.charge(cost::BASE)?;
        Ok(())
    }
}

impl vtypes::Host for HostState {}

/// True for a registry code of SN-7 (WIT `synth-role`).
fn valid_synth_role(code: u8) -> bool {
    matches!(code, 1..=4 | 16..=22)
}

impl structure::Host for HostState {
    /// ADR-0029: declare a virtual container over a run of the parent's observed children. The
    /// host decodes and buffers the effect; the core resolves the span on every change of the
    /// parent's children, applies the tier and bounds and writes the mirror.
    fn group(&mut self, parent: facts::FactTarget, g: structure::Vgroup) -> Result<()> {
        self.charge(cost::BASE)?;
        if !self.allowed(Perms::STRUCTURE) {
            return Ok(());
        }
        let parent = match parent {
            facts::FactTarget::Node(h) => match self.node(h) {
                Some(i) => i,
                None => return Ok(()),
            },
            facts::FactTarget::Anchor(_) | facts::FactTarget::Selector(_) => {
                self.counters.unsupported += 1;
                return Ok(());
            }
        };
        if g.id == 0 || !valid_synth_role(g.role) {
            self.malformed = true;
            return Ok(());
        }
        if g.name.id.is_empty() || g.name.id.len() > MSG_ID_MAX || g.name.args.len() > MSG_ARGS_MAX
        {
            self.malformed = true;
            return Ok(());
        }
        let mut name_args = Vec::with_capacity(g.name.args.len());
        for (k, v) in g.name.args {
            if k.is_empty()
                || k.len() > MSG_ARG_NAME_MAX
                || v.len() > 1024
                || !self.cap(Cap::Text, v.len())
            {
                self.malformed = true;
                return Ok(());
            }
            name_args.push((k, v));
        }
        let Some(span) = self.span(g.span) else {
            self.malformed = true;
            return Ok(());
        };
        // At most 16 offers per call (WIT comment).
        if self
            .effects
            .iter()
            .filter(|e| matches!(e, Effect::Group { .. } | Effect::Ungroup { .. }))
            .count()
            >= 16
        {
            self.malformed = true;
            return Ok(());
        }
        self.push_other(
            Effect::Group {
                parent,
                group: GroupData {
                    id: g.id,
                    role: g.role,
                    name_id: g.name.id,
                    name_args,
                    span,
                },
            },
            0,
        );
        Ok(())
    }

    /// ADR-0029: withdraw the container `id` on `parent`.
    fn ungroup(&mut self, parent: facts::FactTarget, id: u16) -> Result<()> {
        self.charge(cost::BASE)?;
        if !self.allowed(Perms::STRUCTURE) {
            return Ok(());
        }
        let parent = match parent {
            facts::FactTarget::Node(h) => match self.node(h) {
                Some(i) => i,
                None => return Ok(()),
            },
            facts::FactTarget::Anchor(_) | facts::FactTarget::Selector(_) => {
                self.counters.unsupported += 1;
                return Ok(());
            }
        };
        if id == 0 {
            self.malformed = true;
            return Ok(());
        }
        self.push_other(Effect::Ungroup { parent, id }, 0);
        Ok(())
    }

    /// ADR-0030 RL-2: the one thing a plugin may say about a list's extent. A list node only;
    /// the core admits it by tier (T2 built, T3-trusted built and tainted, T3 advisory) and
    /// enforces the per-scope bound.
    fn set_extent(&mut self, target: facts::FactTarget, e: structure::Extent) -> Result<()> {
        self.charge(cost::BASE)?;
        if !self.allowed(Perms::STRUCTURE) {
            return Ok(());
        }
        let node = match target {
            facts::FactTarget::Node(h) => match self.node(h) {
                Some(i) => i,
                None => return Ok(()),
            },
            facts::FactTarget::Anchor(_) | facts::FactTarget::Selector(_) => {
                self.counters.unsupported += 1;
                return Ok(());
            }
        };
        let open_ended = match e {
            structure::Extent::OpenEnded => true,
            structure::Extent::Unknown => false,
        };
        self.push_other(Effect::Extent { node, open_ended }, 0);
        Ok(())
    }
}

impl HostState {
    /// Decode one WIT `member-spec`, verifying node handles. `None` for a malformed selector id
    /// or an unknown handle (forged handles are counted by [`HostState::node`]).
    fn member(&mut self, m: structure::MemberSpec) -> Option<MemberData> {
        match m {
            structure::MemberSpec::Node(h) => self.node(h).map(MemberData::Node),
            structure::MemberSpec::FirstChild => Some(MemberData::FirstChild),
            structure::MemberSpec::FirstMatch(id) if id != 0 => Some(MemberData::FirstMatch(id)),
            structure::MemberSpec::LastMatch(id) if id != 0 => Some(MemberData::LastMatch(id)),
            structure::MemberSpec::FirstMatch(_) | structure::MemberSpec::LastMatch(_) => None,
        }
    }

    /// Decode a WIT `span`; `None` when a selector id is zero or a handle is invalid.
    fn span(&mut self, s: structure::Span) -> Option<SpanData> {
        match s {
            structure::Span::Range((a, b)) => {
                Some(SpanData::Range(self.member(a)?, self.member(b)?))
            }
            structure::Span::Until((a, id)) if id != 0 => {
                Some(SpanData::Until(self.member(a)?, id))
            }
            structure::Span::Set(id) if id != 0 => Some(SpanData::Set(id)),
            structure::Span::Until(..) | structure::Span::Set(_) => None,
        }
    }

    /// Decode a WIT step target, verifying node handles and refusing system-scope nodes for
    /// third parties at once (ADR-0028 VS-5/VS-6).
    fn vtarget(&mut self, t: vtypes::StepTarget) -> Option<VTarget> {
        match t {
            vtypes::StepTarget::Host => Some(VTarget::Host),
            vtypes::StepTarget::Sub(h) => self.node(h).map(VTarget::Sub),
            vtypes::StepTarget::SubMatch(id) => (id != 0).then_some(VTarget::SubMatch(id)),
            vtypes::StepTarget::Awaited => Some(VTarget::Awaited),
        }
    }

    fn vaim(&mut self, a: vtypes::Aim) -> Option<VAim> {
        match a {
            vtypes::Aim::Centre => Some(VAim::Centre),
            vtypes::Aim::At((x, y)) => (x <= 1000 && y <= 1000).then_some(VAim::At { x, y }),
            // The outside target is a plain step target.
            vtypes::Aim::Outside(t) => self.vtarget(t).map(VAim::Outside),
        }
    }

    /// Convert one WIT step; `None` when a target handle did not verify or a value is outside
    /// the closed set (the offer is then dropped and counted as malformed).
    fn vstep(&mut self, s: vtypes::Step) -> Option<VStep> {
        match s {
            vtypes::Step::Invoke((t, class)) => {
                let t = self.vtarget(t)?;
                if class > 8 && class != u16::MAX {
                    self.malformed = true;
                    return None;
                }
                Some(VStep::Invoke(t, class))
            }
            vtypes::Step::Focus(t) => self.vtarget(t).map(VStep::Focus),
            vtypes::Step::ScrollIntoView(t) => self.vtarget(t).map(VStep::ScrollIntoView),
            vtypes::Step::Cursor(t) => self.vtarget(t).map(VStep::Cursor),
            vtypes::Step::Pointer(p) => {
                let target = self.vtarget(p.target)?;
                let aim = self.vaim(p.aim)?;
                let button = match p.button {
                    vtypes::Button::Left => VButton::Left,
                    vtypes::Button::Middle => VButton::Middle,
                    vtypes::Button::Right => VButton::Right,
                };
                if p.clicks != 1 && p.clicks != 2 {
                    self.malformed = true;
                    return None;
                }
                // T3 never injects pointer clicks (ADR-0028 VA-5, ADR-0032 §4.5).
                if self.tier != TrustTier::FirstParty {
                    self.malformed = true;
                    return None;
                }
                Some(VStep::Pointer(VPointer {
                    target,
                    button,
                    clicks: p.clicks,
                    aim,
                }))
            }
            vtypes::Step::Hover(p) => {
                let target = self.vtarget(p.target)?;
                let aim = self.vaim(p.aim)?;
                Some(VStep::Hover(VHover { target, aim }))
            }
            vtypes::Step::Keys(chords) => {
                let mut out = Vec::with_capacity(chords.len());
                for c in chords {
                    // KS-4: modifiers bits 0..=2 only. VS-7: a printable keysym needs Ctrl or
                    // Alt (no text entry).
                    if c.mods & !0b111 != 0 {
                        self.malformed = true;
                        return None;
                    }
                    let printable =
                        (0x20..=0x7e).contains(&c.keysym) || (0xa0..=0x2fff).contains(&c.keysym);
                    if printable && c.mods & 0b110 == 0 {
                        self.malformed = true;
                        return None;
                    }
                    out.push(VChord {
                        keysym: c.keysym,
                        mods: c.mods,
                    });
                }
                if out.is_empty() || out.len() > crate::package::MAX_VACTION_STEPS {
                    self.malformed = true;
                    return None;
                }
                Some(VStep::Keys(out))
            }
            vtypes::Step::AwaitNode(a) => {
                if !(50..=1500).contains(&a.within_ms) || a.selector == 0 {
                    self.malformed = true;
                    return None;
                }
                Some(VStep::Await(VAwait {
                    selector: a.selector,
                    within_ms: a.within_ms,
                }))
            }
            vtypes::Step::Activate(a) => {
                let target = self.vtarget(a.target)?;
                let intent = match a.intent {
                    vtypes::ActivateIntent::Primary => ActivateIntent::Primary,
                    vtypes::ActivateIntent::DoubleClick => ActivateIntent::DoubleClick,
                    vtypes::ActivateIntent::ContextMenu => ActivateIntent::ContextMenu,
                    vtypes::ActivateIntent::Toggle => ActivateIntent::Toggle,
                    vtypes::ActivateIntent::Select => ActivateIntent::Select,
                    vtypes::ActivateIntent::Expand => ActivateIntent::Expand,
                };
                let verify = match a.verify {
                    None => None,
                    Some(v) => {
                        if !(50..=1500).contains(&v.within_ms) {
                            self.malformed = true;
                            return None;
                        }
                        let kind = match v.kind {
                            vtypes::VerifyKind::State => VerifyKind::State,
                            vtypes::VerifyKind::Children => VerifyKind::Children,
                            vtypes::VerifyKind::FocusOrWindow => VerifyKind::FocusOrWindow,
                            vtypes::VerifyKind::Any => VerifyKind::Any,
                        };
                        Some(VerifySpec {
                            kind,
                            within_ms: v.within_ms,
                        })
                    }
                };
                Some(VStep::Activate(VActivate {
                    target,
                    intent,
                    verify,
                }))
            }
        }
    }
}

impl vactions::Host for HostState {
    fn offer(&mut self, host: facts::FactTarget, a: vtypes::Vaction) -> Result<()> {
        self.charge(cost::BASE)?;
        if !self.allowed(Perms::OFFER_ACTIONS) {
            return Ok(());
        }
        let node = match host {
            facts::FactTarget::Node(h) => match self.node(h) {
                Some(i) => i,
                None => return Ok(()),
            },
            facts::FactTarget::Anchor(_) | facts::FactTarget::Selector(_) => {
                self.counters.unsupported += 1;
                return Ok(());
            }
        };
        if a.id == 0 {
            self.malformed = true;
            return Ok(());
        }
        // PA-5: the step list is length-checked before copy against the 64-effects-per-call
        // limit; a longer list is a malformed effect, never truncated.
        if a.steps.is_empty() || a.steps.len() > MAX_OTHER_EFFECTS_PER_CALL {
            self.malformed = true;
            return Ok(());
        }
        if a.label.id.is_empty()
            || a.label.id.len() > MSG_ID_MAX
            || a.label.args.len() > MSG_ARGS_MAX
        {
            self.malformed = true;
            return Ok(());
        }
        let mut label_args = Vec::with_capacity(a.label.args.len());
        for (k, v) in a.label.args {
            if k.is_empty()
                || k.len() > MSG_ARG_NAME_MAX
                || v.len() > 1024
                || !self.cap(Cap::Text, v.len())
            {
                self.malformed = true;
                return Ok(());
            }
            label_args.push((k, v));
        }
        let mut steps = Vec::with_capacity(a.steps.len());
        let third_owner = self.tier != TrustTier::FirstParty;
        let mut after_action = false;
        for s in a.steps {
            let Some(step) = self.vstep(s) else {
                return Ok(());
            };
            // ADR-0028 §2.4: each step needs its own grant; third-party await-node only after
            // invoke/focus/hover (ADR-0032 §4.5).
            let need = match &step {
                VStep::Invoke(..) | VStep::Focus(_) => Some(Perms::ACT),
                VStep::Activate(_) => Some(Perms::WEB_EVENTS),
                VStep::ScrollIntoView(_) | VStep::Cursor(_) => Some(Perms::NAVIGATE),
                VStep::Pointer(_) => Some(Perms::POINTER),
                VStep::Hover(_) => Some(Perms::HOVER),
                VStep::Keys(_) => Some(Perms::KEYS),
                VStep::Await(_) => None,
            };
            if let Some(p) = need
                && !self.grants.contains(p)
            {
                self.malformed = true;
                return Ok(());
            }
            if let VStep::Keys(chords) = &step {
                for c in chords {
                    if !self
                        .key_chords
                        .iter()
                        .any(|&(keysym, mods)| keysym == c.keysym && mods == c.mods)
                    {
                        self.malformed = true;
                        return Ok(());
                    }
                }
            }
            // ADR-0040 §2.5: activate is first-party only in 0.12.
            if matches!(step, VStep::Activate(_)) && third_owner {
                self.malformed = true;
                return Ok(());
            }
            if matches!(step, VStep::Await(_)) && third_owner && !after_action {
                self.malformed = true;
                return Ok(());
            }
            if matches!(
                step,
                VStep::Invoke(..) | VStep::Focus(_) | VStep::Hover(_) | VStep::Activate(_)
            ) {
                after_action = true;
            }
            steps.push(step);
        }
        // Budget one effect per step against the per-call cap (PA-5).
        self.other = self.other.saturating_add(steps.len());
        if self.other > MAX_OTHER_EFFECTS_PER_CALL {
            self.malformed = true;
            return Ok(());
        }
        let third = self.tier != TrustTier::FirstParty;
        let destructive = a.kind >= 64;
        if destructive && a.primary {
            self.malformed = true;
            return Ok(());
        }
        // ADR-0028 r5: show = checkbox is first-party Toggle/Select non-destructive only.
        let wants_checkbox = matches!(a.show, vtypes::ShowAs::Checkbox);
        if wants_checkbox && !third && (destructive || !matches!(a.kind, 6 | 11)) {
            self.malformed = true;
            return Ok(());
        }
        // T3: never primary, never a virtual control (degrade to attached).
        let primary = a.primary && !third;
        let show_button = matches!(a.show, vtypes::ShowAs::Button) && !third;
        let show_checkbox = wants_checkbox && !third;
        self.effects.push(Effect::VActionOffer {
            node,
            action: VActionData {
                id: a.id,
                label_id: a.label.id,
                label_args,
                kind: a.kind,
                primary,
                show_button,
                show_checkbox,
                steps,
            },
        });
        Ok(())
    }

    fn withdraw(&mut self, host: facts::FactTarget, id: u16) -> Result<()> {
        self.charge(cost::BASE)?;
        if !self.allowed(Perms::OFFER_ACTIONS) {
            return Ok(());
        }
        let node = match host {
            facts::FactTarget::Node(h) => match self.node(h) {
                Some(i) => i,
                None => return Ok(()),
            },
            facts::FactTarget::Anchor(_) | facts::FactTarget::Selector(_) => {
                self.counters.unsupported += 1;
                return Ok(());
            }
        };
        if id == 0 {
            self.malformed = true;
            return Ok(());
        }
        self.push_other(Effect::VActionWithdraw { node, id }, 0);
        Ok(())
    }
}

impl input::Host for HostState {
    /// ADR-0032 runtime input declarations are wired by WIT-11; until then dropped and counted.
    fn items(&mut self, container: facts::FactTarget, _rule: input::ItemFocus) -> Result<()> {
        self.charge(cost::BASE)?;
        let _ = self.target(&container);
        if self.allowed(Perms::INPUT_POLICY) {
            self.counters.unsupported += 1;
        }
        Ok(())
    }

    /// ADR-0032 runtime pass-key declarations are wired by WIT-11; until then dropped and
    /// counted.
    fn pass_keys(&mut self, container: facts::FactTarget, _set: u8) -> Result<()> {
        self.charge(cost::BASE)?;
        let _ = self.target(&container);
        if self.allowed(Perms::INPUT_POLICY) {
            self.counters.unsupported += 1;
        }
        Ok(())
    }
}

impl settings::Host for HostState {
    fn get(&mut self, key: String) -> Result<Option<settings::SettingValue>> {
        self.charge(cost::BASE)?;
        let _ = self.cap(Cap::Key, key.len());
        Ok(None)
    }
    fn set(&mut self, key: String, _v: settings::SettingValue) -> Result<()> {
        self.charge(cost::BASE)?;
        let _ = self.cap(Cap::Key, key.len());
        Ok(())
    }
}

impl timers::Host for HostState {
    fn arm(&mut self, _token: u32, _after_ms: u32) -> Result<()> {
        self.charge(cost::BASE)?;
        Ok(())
    }
    fn cancel(&mut self, _token: u32) -> Result<()> {
        self.charge(cost::BASE)?;
        Ok(())
    }
}

impl requests::Host for HostState {
    fn request(
        &mut self,
        _q: requests::Query,
        _b: requests::Budget,
    ) -> Result<std::result::Result<u32, requests::RequestError>> {
        Ok(Err(requests::RequestError::Denied))
    }
    fn cancel(&mut self, _id: u32) -> Result<()> {
        self.charge(cost::BASE)?;
        Ok(())
    }
}

impl diag::Host for HostState {
    fn log(&mut self, level: u8, msg: String) -> Result<()> {
        self.charge(cost::BASE)?;
        if self.cap(Cap::LogMessage, msg.len()) {
            self.push_other(Effect::Log(level, msg), 0);
        }
        Ok(())
    }
    fn now_ms(&mut self) -> Result<Option<u64>> {
        self.charge(cost::BASE)?;
        // No clock in the writer lane (determinism, §2.4.5).
        Ok(None)
    }
}
