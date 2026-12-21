// SPDX-License-Identifier: GPL-3.0-or-later
//! Tree state, validation V-1..V-12 and diff/event derivation (ADR-0014 sections 4.3, 4.4, 5.2).
//!
//! All input is untrusted: validation and application are total, never panic, and a violated
//! frame is rejected as a whole (`Result<Applied, UpdateError>`). The previous state is never
//! mutated by [`validate`]; [`TreeState::apply`] validates and commits atomically.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::{Duration, Instant};

use gorca_model::sem::Notes;
use gorca_model::{LocalId, PropMask, Role};

use crate::contract::{
    CONTRACT_VERSION, CUSTOM_ACTION_PREFIX, KNOWN_STATE_MASK, Limits, LivePoliteness, NodeId,
    NodeProps, NodeUpdate, RectF, TextData, TextLine, TreeId, TreeInfo, TreeUpdate, ValueData,
    WindowInfo, is_known_action,
};
use crate::identity::{APP_ROOT_LOCAL, Interner};
use crate::roles::role_of;
use crate::text::{TextDiff, diff_text};

/// A validation or apply failure. A violation rejects the whole frame, never the process.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum UpdateError {
    /// V-1: encoded frame exceeds the byte limit.
    #[error("frame of {bytes} bytes exceeds the {max}-byte limit")]
    FrameTooLarge { bytes: usize, max: usize },
    /// V-2: no tree metadata on the first update of a tree (or no active tree to target).
    #[error("tree metadata is required on the first update of a tree")]
    MissingTreeInfo,
    /// V-2: `TreeId(0)` is reserved for the synthetic application root.
    #[error("tree id {0} is reserved")]
    ReservedTreeId(u64),
    /// V-2: scale must be finite and within `[0.1, 16]`.
    #[error("invalid scale {0}")]
    InvalidScale(f64),
    /// V-2: window geometry is non-finite, negative or out of range.
    #[error("invalid window info: {0}")]
    InvalidWindow(&'static str),
    /// V-1: too many node records in one update.
    #[error("update carries {count} nodes (limit {max})")]
    TooManyNodes { count: usize, max: usize },
    /// V-1: too many live nodes in one tree.
    #[error("tree would have {count} live nodes (limit {max})")]
    TooManyTreeNodes { count: usize, max: usize },
    /// Too many live trees in one application scope.
    #[error("app would have {count} live trees (limit {max})")]
    TooManyTrees { count: usize, max: usize },
    /// Too many live nodes across the trees of one application scope.
    #[error("app would have {count} live nodes across its trees (limit {max})")]
    TooManyTotalNodes { count: usize, max: usize },
    /// Too much live text bytes across the trees of one application scope.
    #[error("app would hold {bytes} live text bytes (limit {max})")]
    TooManyTextBytes { bytes: usize, max: usize },
    /// The update exceeded its wall-clock work budget (aborted before commit).
    #[error("update work budget exceeded")]
    WorkBudgetExceeded,
    /// V-1: too many child edges in one update.
    #[error("update carries {count} child edges (limit {max})")]
    TooManyEdges { count: usize, max: usize },
    /// V-1/V-4: reachable depth exceeds the limit.
    #[error("tree depth {depth} exceeds the limit {max}")]
    TooDeep { depth: usize, max: usize },
    /// V-3: a node id appears twice in one update.
    #[error("duplicate node id {0:?} in one update")]
    DuplicateNodeId(NodeId),
    /// V-3: a node lists itself as a child.
    #[error("node {0:?} lists itself as a child")]
    SelfChild(NodeId),
    /// V-3: a child id appears twice in one parent's list.
    #[error("parent {parent:?} lists child {child:?} twice")]
    DuplicateChild { parent: NodeId, child: NodeId },
    /// V-3: a child id is neither in the update nor a live node of the tree.
    #[error("parent {parent:?} names unknown child {child:?}")]
    UnknownChild { parent: NodeId, child: NodeId },
    /// V-3: a child has two parents in the post-update tree.
    #[error("node {child:?} has two parents: {first:?} and {second:?}")]
    MultipleParents {
        child: NodeId,
        first: NodeId,
        second: NodeId,
    },
    /// V-3: the same id is both in `nodes` and in `removed`.
    #[error("node {0:?} is both present and removed")]
    RemovedNodePresent(NodeId),
    /// V-3: an explicitly removed node is still referenced by a live parent.
    #[error("removed node {child:?} is still referenced by parent {parent:?}")]
    RemovedStillReferenced { parent: NodeId, child: NodeId },
    /// V-5: the root has a parent.
    #[error("root {0:?} has a parent")]
    RootHasParent(NodeId),
    /// V-4: the post-update child graph contains a cycle.
    #[error("cycle through node {0:?}")]
    Cycle(NodeId),
    /// V-5: the root does not exist after applying the update.
    #[error("root {0:?} is missing after the update")]
    RootMissing(NodeId),
    /// V-5: focus names a node that is not live after the update.
    #[error("focused node {0:?} is not live")]
    FocusNotLive(NodeId),
    /// Text runs are never nodes (N-3); a node record with role `text_run` is rejected.
    #[error("node {0:?} is a text run; text runs are flattened into their container")]
    TextRunNode(NodeId),
    /// The app-scope `LocalId` serial space is exhausted.
    #[error("LocalId serial space exhausted")]
    IdentitySpaceExhausted,
    /// An internal state invariant was violated (never caused by valid state).
    #[error("internal tree state invariant: {0}")]
    InternalState(&'static str),
}

/// Per-update diagnostic counters (the connector accumulates and exposes them redacted).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ApplyStats {
    pub truncated_strings: u32,
    pub unknown_state_bits: u32,
    pub unmapped_roles: u32,
    pub bad_bounds: u32,
    pub bad_value: u32,
    pub clamped_offsets: u32,
    pub malformed_selections: u32,
    pub truncated_selections: u32,
    pub malformed_lines: u32,
    pub truncated_lines: u32,
    pub malformed_properties: u32,
    pub unknown_actions: u32,
    pub custom_actions: u32,
    pub truncated_actions: u32,
    pub nodes_added: u32,
    pub nodes_updated: u32,
    pub nodes_removed: u32,
    /// Live-region announcements withheld because the target was secret (X-1/X-5/X-6).
    pub announcements_withheld: u32,
}

/// Whether a changed node was added or already existed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NodeChangeKind {
    Added,
    Updated,
}

/// One node record the connector should snapshot (added or changed).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NodeChange {
    pub id: NodeId,
    pub local: LocalId,
    pub kind: NodeChangeKind,
    /// Snapshot fields that changed (`CHILDREN`/`PARENT` included; text is in events).
    pub changed: PropMask,
    pub parent: Option<LocalId>,
    pub old_parent: Option<LocalId>,
}

/// Why a node was tombstoned.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RemoveReason {
    /// Listed in the update's `removed`.
    Explicit,
    /// Unreachable from the root after the update.
    Unreachable,
    /// A full update did not mention the previously live node.
    FullReplace,
    /// The whole tree was removed.
    TreeClosed,
}

/// One tombstoned node.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RemovedNode {
    pub tree: TreeId,
    pub id: NodeId,
    pub local: LocalId,
    pub parent: Option<LocalId>,
    pub reason: RemoveReason,
}

/// A core-facing change derived by diffing the previous tree state against the new one.
#[derive(Clone, PartialEq)]
pub enum DerivedEvent {
    /// A tree (window/surface) appeared as a child of the synthetic application root.
    TreeAdded { tree: TreeId, root: LocalId },
    /// A tree was removed (its nodes were already emitted one by one).
    TreeRemoved { tree: TreeId },
    /// The tree's focus changed (`None` = the tree has no focus).
    FocusChanged { tree: TreeId, node: Option<LocalId> },
    /// A node's snapshot fields changed; the exact `PropMask` bits are set.
    PropertiesChanged { node: LocalId, mask: PropMask },
    /// The node's ordered child list changed (or a child was added/removed/moved).
    ChildrenChanged { node: LocalId },
    /// The node was tombstoned (explicit, unreachable or tree closed).
    NodeRemoved { node: LocalId },
    /// A text container's text changed (scalar prefix/suffix diff, per container).
    TextChanged { node: LocalId, delta: TextDiff },
    /// A text container's caret changed (clamped scalar offset).
    CaretMoved { node: LocalId, offset: u32 },
    /// A text container's selection ranges changed.
    SelectionChanged { node: LocalId },
    /// A live region's label or text changed on a non-secret target.
    Announcement {
        node: LocalId,
        text: String,
        politeness: gorca_model::event::Politeness,
    },
}

impl fmt::Debug for DerivedEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DerivedEvent::TreeAdded { tree, root } => f
                .debug_struct("TreeAdded")
                .field("tree", tree)
                .field("root", root)
                .finish(),
            DerivedEvent::TreeRemoved { tree } => {
                f.debug_struct("TreeRemoved").field("tree", tree).finish()
            }
            DerivedEvent::FocusChanged { tree, node } => f
                .debug_struct("FocusChanged")
                .field("tree", tree)
                .field("node", node)
                .finish(),
            DerivedEvent::PropertiesChanged { node, mask } => f
                .debug_struct("PropertiesChanged")
                .field("node", node)
                .field("mask", mask)
                .finish(),
            DerivedEvent::ChildrenChanged { node } => f
                .debug_struct("ChildrenChanged")
                .field("node", node)
                .finish(),
            DerivedEvent::NodeRemoved { node } => {
                f.debug_struct("NodeRemoved").field("node", node).finish()
            }
            DerivedEvent::TextChanged { node, delta } => f
                .debug_struct("TextChanged")
                .field("node", node)
                .field("delta", delta)
                .finish(),
            DerivedEvent::CaretMoved { node, offset } => f
                .debug_struct("CaretMoved")
                .field("node", node)
                .field("offset", offset)
                .finish(),
            DerivedEvent::SelectionChanged { node } => f
                .debug_struct("SelectionChanged")
                .field("node", node)
                .finish(),
            DerivedEvent::Announcement {
                node,
                text,
                politeness,
            } => f
                .debug_struct("Announcement")
                .field("node", node)
                .field("chars", &text.chars().count())
                .field("politeness", politeness)
                .finish(),
        }
    }
}

/// The applied result of one accepted update.
#[derive(Clone, Debug, PartialEq)]
pub struct Applied {
    pub tree: TreeId,
    pub full: bool,
    pub root: NodeId,
    pub root_local: LocalId,
    pub focus: Option<NodeId>,
    pub focus_local: Option<LocalId>,
    /// Added or changed nodes (snapshots to push).
    pub nodes: Vec<NodeChange>,
    /// Tombstoned nodes (old `LocalId`s).
    pub removed: Vec<RemovedNode>,
    /// Coalesced change events in deterministic order.
    pub events: Vec<DerivedEvent>,
    pub stats: ApplyStats,
}

/// Result of removing a whole tree (V-11).
#[derive(Clone, Debug, PartialEq)]
pub struct TreeRemoval {
    pub tree: TreeId,
    pub nodes: Vec<RemovedNode>,
    pub events: Vec<DerivedEvent>,
}

// ---------------------------------------------------------------------------------------------
// Validated node and tree state
// ---------------------------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct CleanNode {
    id: NodeId,
    role: String,
    states: u64,
    label: Option<String>,
    description: Option<String>,
    value: Option<ValueData>,
    bounds: Option<RectF>,
    children: Vec<NodeId>,
    actions: Vec<String>,
    text: Option<TextData>,
    props: NodeProps,
    accessible_id: Option<String>,
    notes: Notes,
}

impl fmt::Debug for CleanNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CleanNode")
            .field("id", &self.id)
            .field("role_bytes", &self.role.len())
            .field("states", &format_args!("{:#x}", self.states))
            .field("children", &self.children.len())
            .field("notes", &self.notes)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq)]
struct StoredNode {
    clean: CleanNode,
    local: LocalId,
    parent: Option<NodeId>,
}

#[derive(Clone, Debug)]
struct Tree {
    info: TreeInfo,
    root: NodeId,
    focus: Option<NodeId>,
    nodes: HashMap<NodeId, StoredNode>,
    text_bytes: usize,
}

/// One validated node record borrowed from a [`TreeState`].
pub struct NodeView<'a> {
    pub tree: TreeId,
    pub id: NodeId,
    pub local: LocalId,
    pub parent: Option<NodeId>,
    pub role: &'a str,
    pub states: u64,
    pub label: Option<&'a str>,
    pub description: Option<&'a str>,
    pub value: Option<&'a ValueData>,
    pub bounds: Option<RectF>,
    pub children: &'a [NodeId],
    pub actions: &'a [String],
    pub text: Option<&'a TextData>,
    pub props: &'a NodeProps,
    pub accessible_id: Option<&'a str>,
    pub notes: Notes,
    /// Effective physical-to-logical scale (default 1.0).
    pub scale: f64,
    pub is_root: bool,
    pub window_active: bool,
    pub is_tree_focus: bool,
}

impl fmt::Debug for NodeView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeView")
            .field("tree", &self.tree)
            .field("id", &self.id)
            .field("local", &self.local)
            .field("role_bytes", &self.role.len())
            .field("states", &format_args!("{:#x}", self.states))
            .field("children", &self.children.len())
            .field("is_root", &self.is_root)
            .finish_non_exhaustive()
    }
}

impl NodeView<'_> {
    /// Bounds converted from physical pixels to window-local logical pixels (`Rect`).
    pub fn bounds_rect(&self) -> Option<gorca_model::Rect> {
        self.bounds.and_then(|r| rect_to_logical(r, self.scale))
    }

    /// True when the node is a secret field (X-1 role or explicit secret property).
    pub fn is_secret(&self) -> bool {
        role_of(self.role).secret || self.props.secret == Some(true)
    }

    /// The node's caret anchored to this container, clamped to its current text length.
    pub fn anchor(&self, offset: u32) -> Option<crate::text::CursorAnchor> {
        self.text.map(|t| t.anchor_at(self.local, offset))
    }
}

impl RectF {
    /// Convert physical tree-root-relative bounds to logical window-local `Rect` (V-6).
    /// Rounds to nearest and saturates at the model integer bounds; `None` for invalid input.
    pub fn to_logical_rect(self, scale: f64) -> Option<gorca_model::Rect> {
        rect_to_logical(self, scale)
    }
}

#[allow(clippy::cast_possible_truncation)]
fn round_i32(v: f64) -> i32 {
    let r = v.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX));
    r as i32
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn round_u32(v: f64) -> u32 {
    let r = v.round().clamp(0.0, f64::from(u32::MAX));
    r as u32
}

fn rect_to_logical(r: RectF, scale: f64) -> Option<gorca_model::Rect> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    if !(r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite())
        || r.w < 0.0
        || r.h < 0.0
    {
        return None;
    }
    let x = r.x / scale;
    let y = r.y / scale;
    let w = r.w / scale;
    let h = r.h / scale;
    Some(gorca_model::Rect {
        x: round_i32(x),
        y: round_i32(y),
        w: round_u32(w),
        h: round_u32(h),
    })
}

/// The state of all trees of one application scope.
pub struct TreeState {
    trees: HashMap<TreeId, Tree>,
    interner: Interner,
    active: Option<TreeId>,
    local_index: HashMap<LocalId, (TreeId, NodeId)>,
    text_bytes: usize,
}

impl Default for TreeState {
    fn default() -> TreeState {
        TreeState::new()
    }
}

impl fmt::Debug for TreeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TreeState")
            .field("trees", &self.trees.len())
            .field("nodes", &self.node_count_total())
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

impl TreeState {
    /// An empty state with a fresh app-scope interner.
    pub fn new() -> TreeState {
        TreeState {
            trees: HashMap::new(),
            interner: Interner::new(),
            active: None,
            local_index: HashMap::new(),
            text_bytes: 0,
        }
    }

    /// The tree a metadata-less update targets (the last tree metadata applied).
    pub fn active_tree(&self) -> Option<TreeId> {
        self.active
    }

    /// Live tree ids (unordered).
    pub fn tree_ids(&self) -> impl Iterator<Item = TreeId> + '_ {
        self.trees.keys().copied()
    }

    /// True when a tree exists.
    pub fn contains_tree(&self, tree: TreeId) -> bool {
        self.trees.contains_key(&tree)
    }

    /// Stored metadata of one tree.
    pub fn tree_info(&self, tree: TreeId) -> Option<&TreeInfo> {
        self.trees.get(&tree).map(|t| &t.info)
    }

    /// The root node id of one tree.
    pub fn root(&self, tree: TreeId) -> Option<NodeId> {
        self.trees.get(&tree).map(|t| t.root)
    }

    /// The focused node id of one tree.
    pub fn focus(&self, tree: TreeId) -> Option<NodeId> {
        self.trees.get(&tree).and_then(|t| t.focus)
    }

    /// Effective physical-to-logical scale (default 1.0).
    pub fn effective_scale(&self, tree: TreeId) -> f64 {
        self.trees
            .get(&tree)
            .and_then(|t| t.info.scale)
            .unwrap_or(1.0)
    }

    /// Live node count of one tree.
    pub fn node_count(&self, tree: TreeId) -> usize {
        self.trees.get(&tree).map_or(0, |t| t.nodes.len())
    }

    /// Live node count across every tree of the app scope.
    pub fn node_count_total(&self) -> usize {
        self.trees.values().map(|t| t.nodes.len()).sum()
    }

    /// Total live text-container bytes across every tree of the app scope.
    pub fn total_text_bytes(&self) -> usize {
        self.text_bytes
    }

    /// True when `local` is secret by X-1/X-6 (secret node, secret ancestor, or inside a
    /// modal dialog whose subtree holds a secret node), or has a secret descendant. The core
    /// re-checks this for defense in depth; the connector never forwards such announcements.
    pub fn is_secret_local(&self, local: LocalId) -> bool {
        let Some(&(tree_id, id)) = self.local_index.get(&local) else {
            return false;
        };
        let Some(tree) = self.trees.get(&tree_id) else {
            return false;
        };
        let get_clean = |id: NodeId| tree.nodes.get(&id).map(|s| &s.clean);
        let parent_of = |id: NodeId| tree.nodes.get(&id).and_then(|s| s.parent);
        let mut budget = WorkBudget::unbounded();
        node_is_secret_target(id, &get_clean, &parent_of, &mut budget).unwrap_or(true)
    }

    /// The live `LocalId` of a tree node.
    pub fn local_of(&self, tree: TreeId, id: NodeId) -> Option<LocalId> {
        self.trees
            .get(&tree)
            .and_then(|t| t.nodes.get(&id))
            .map(|s| s.local)
    }

    /// The `(TreeId, NodeId)` of a local id.
    pub fn pair_of(&self, local: LocalId) -> Option<(TreeId, NodeId)> {
        self.local_index.get(&local).copied()
    }

    /// A validated view of one node.
    pub fn node(&self, tree: TreeId, id: NodeId) -> Option<NodeView<'_>> {
        let t = self.trees.get(&tree)?;
        let s = t.nodes.get(&id)?;
        Some(NodeView {
            tree,
            id,
            local: s.local,
            parent: s.parent,
            role: &s.clean.role,
            states: s.clean.states,
            label: s.clean.label.as_deref(),
            description: s.clean.description.as_deref(),
            value: s.clean.value.as_ref(),
            bounds: s.clean.bounds,
            children: &s.clean.children,
            actions: &s.clean.actions,
            text: s.clean.text.as_ref(),
            props: &s.clean.props,
            accessible_id: s.clean.accessible_id.as_deref(),
            notes: s.clean.notes,
            scale: t.info.scale.unwrap_or(1.0),
            is_root: t.root == id,
            window_active: t.info.window.as_ref().is_some_and(|w| w.active),
            is_tree_focus: t.focus == Some(id),
        })
    }

    /// A validated view of one node by its app-local `LocalId`.
    pub fn node_by_local(&self, local: LocalId) -> Option<NodeView<'_>> {
        let &(tree, id) = self.local_index.get(&local)?;
        self.node(tree, id)
    }

    /// Validate and apply one update atomically, returning the derived changes/events.
    pub fn apply(&mut self, update: &TreeUpdate, limits: &Limits) -> Result<Applied, UpdateError> {
        let (applied, plan) = plan(self, update, limits, None)?;
        self.commit(plan);
        Ok(applied)
    }

    /// Validate and apply one update atomically under a wall-clock work budget. A budget
    /// overrun aborts before commit and leaves the previous state untouched.
    pub fn apply_budgeted(
        &mut self,
        update: &TreeUpdate,
        limits: &Limits,
        budget: Duration,
    ) -> Result<Applied, UpdateError> {
        let deadline = Instant::now() + budget;
        let (applied, plan) = plan(self, update, limits, Some(deadline))?;
        if Instant::now() >= deadline {
            return Err(UpdateError::WorkBudgetExceeded);
        }
        self.commit(plan);
        Ok(applied)
    }

    /// Remove a tree and tombstone all its nodes (V-11).
    pub fn remove_tree(&mut self, tree_id: TreeId) -> TreeRemoval {
        let Some(tree) = self.trees.remove(&tree_id) else {
            return TreeRemoval {
                tree: tree_id,
                nodes: Vec::new(),
                events: Vec::new(),
            };
        };
        self.text_bytes = self.text_bytes.saturating_sub(tree.text_bytes);
        let mut pair_remove: Vec<(TreeId, NodeId)> = Vec::with_capacity(tree.nodes.len());
        let mut entries: Vec<RemovedNode> = Vec::with_capacity(tree.nodes.len());
        for (&id, s) in &tree.nodes {
            let parent = s.parent.and_then(|p| tree.nodes.get(&p).map(|ps| ps.local));
            entries.push(RemovedNode {
                tree: tree_id,
                id,
                local: s.local,
                parent,
                reason: RemoveReason::TreeClosed,
            });
            pair_remove.push((tree_id, id));
        }
        entries.sort_by_key(|r| r.local);
        pair_remove.sort_by_key(|(_, id)| *id);
        let mut events = Vec::new();
        for r in &entries {
            self.local_index.remove(&r.local);
            self.interner.remove(tree_id, r.id);
            events.push(DerivedEvent::NodeRemoved { node: r.local });
        }
        if tree.focus.is_some() {
            events.push(DerivedEvent::FocusChanged {
                tree: tree_id,
                node: None,
            });
        }
        let mut seen = HashSet::new();
        push_children(&mut events, &mut seen, APP_ROOT_LOCAL);
        events.push(DerivedEvent::TreeRemoved { tree: tree_id });
        if self.active == Some(tree_id) {
            self.active = None;
        }
        TreeRemoval {
            tree: tree_id,
            nodes: entries,
            events,
        }
    }

    fn commit(&mut self, d: PlanDelta) {
        let PlanDelta {
            tree: tree_id,
            info,
            root,
            focus,
            cleaned,
            upserts,
            removed,
            local_add,
            pair_remove,
            next_serial,
            text_bytes,
            total_text_bytes,
        } = d;
        self.interner
            .commit_plan(&pair_remove, &local_add, next_serial);

        match self.trees.entry(tree_id) {
            Entry::Vacant(v) => {
                v.insert(Tree {
                    info,
                    root,
                    focus,
                    nodes: HashMap::new(),
                    text_bytes: 0,
                });
            }
            Entry::Occupied(mut o) => {
                let t = o.get_mut();
                t.info = info;
                t.root = root;
                t.focus = focus;
            }
        }
        self.text_bytes = total_text_bytes;

        let mut cleaned: Vec<Option<CleanNode>> = cleaned.into_iter().map(Some).collect();
        let mut parent_updates: Vec<(NodeId, Option<NodeId>)> = Vec::new();
        let mut inserts: Vec<(NodeId, CleanNode, LocalId, Option<NodeId>)> = Vec::new();
        for (id, idx, local, parent) in upserts {
            match idx {
                Some(i) => {
                    if let Some(c) = cleaned.get_mut(i).and_then(Option::take) {
                        inserts.push((id, c, local, parent));
                    }
                }
                None => parent_updates.push((id, parent)),
            }
        }
        if let Some(t) = self.trees.get_mut(&tree_id) {
            t.text_bytes = text_bytes;
            for (id, parent) in parent_updates {
                if let Some(s) = t.nodes.get_mut(&id) {
                    s.parent = parent;
                }
            }
            for (id, clean, local, parent) in inserts {
                t.nodes.insert(
                    id,
                    StoredNode {
                        clean,
                        local,
                        parent,
                    },
                );
                self.local_index.insert(local, (tree_id, id));
            }
            for id in removed {
                if let Some(s) = t.nodes.remove(&id) {
                    self.local_index.remove(&s.local);
                }
            }
        }
        self.active = Some(tree_id);
    }
}

fn push_children(events: &mut Vec<DerivedEvent>, seen: &mut HashSet<LocalId>, node: LocalId) {
    if seen.insert(node) {
        events.push(DerivedEvent::ChildrenChanged { node });
    }
}

/// Validate one update against the previous state without mutating it (ADR-0014 section 4.3).
pub fn validate(
    prev: &TreeState,
    update: &TreeUpdate,
    limits: &Limits,
) -> Result<Applied, UpdateError> {
    plan(prev, update, limits, None).map(|(applied, _)| applied)
}

/// Check the encoded frame length before decoding/allocation (V-1).
pub fn check_frame_len(bytes: usize, limits: &Limits) -> Result<(), UpdateError> {
    if bytes > limits.max_frame_bytes {
        Err(UpdateError::FrameTooLarge {
            bytes,
            max: limits.max_frame_bytes,
        })
    } else {
        Ok(())
    }
}

struct PlanDelta {
    tree: TreeId,
    info: TreeInfo,
    root: NodeId,
    focus: Option<NodeId>,
    cleaned: Vec<CleanNode>,
    /// `(id, cleaned index or None for a parent-only update, local, parent)`.
    upserts: Vec<(NodeId, Option<usize>, LocalId, Option<NodeId>)>,
    removed: Vec<NodeId>,
    local_add: Vec<(TreeId, NodeId, LocalId)>,
    pair_remove: Vec<(TreeId, NodeId)>,
    next_serial: u64,
    /// New text bytes of the target tree.
    text_bytes: usize,
    /// New total text bytes across every tree of the app scope.
    total_text_bytes: usize,
}

fn validate_window(w: &WindowInfo, lim: &Limits) -> Result<(), UpdateError> {
    for v in [w.origin.0, w.origin.1, w.size.0, w.size.1] {
        if !v.is_finite() {
            return Err(UpdateError::InvalidWindow("non-finite number"));
        }
        if v.abs() > lim.max_window_coord {
            return Err(UpdateError::InvalidWindow("coordinate out of range"));
        }
    }
    if w.size.0 < 0.0 || w.size.1 < 0.0 {
        return Err(UpdateError::InvalidWindow("negative size"));
    }
    Ok(())
}

fn cap_str(s: &str, max: usize, stats: &mut ApplyStats) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    stats.truncated_strings = stats.truncated_strings.saturating_add(1);
    s.get(..end).unwrap_or("").to_owned()
}

fn cap_owned(s: String, max: usize, stats: &mut ApplyStats) -> String {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    stats.truncated_strings = stats.truncated_strings.saturating_add(1);
    s.get(..end).unwrap_or("").to_owned()
}

fn cap_opt_nonempty(s: Option<String>, max: usize, stats: &mut ApplyStats) -> Option<String> {
    let s = s?;
    if s.is_empty() {
        return None;
    }
    let capped = cap_owned(s, max, stats);
    if capped.is_empty() {
        None
    } else {
        Some(capped)
    }
}

fn clean_rect(r: RectF, lim: &Limits, stats: &mut ApplyStats) -> Option<RectF> {
    let ok = r.x.is_finite()
        && r.y.is_finite()
        && r.w.is_finite()
        && r.h.is_finite()
        && r.w >= 0.0
        && r.h >= 0.0
        && r.x.abs() <= lim.max_bounds
        && r.y.abs() <= lim.max_bounds
        && r.w <= lim.max_bounds
        && r.h <= lim.max_bounds;
    if ok {
        Some(r)
    } else {
        stats.bad_bounds = stats.bad_bounds.saturating_add(1);
        None
    }
}

fn clean_window(w: &WindowInfo, lim: &Limits) -> WindowInfo {
    let mut stats = ApplyStats::default();
    let title = cap_str(&w.title, lim.max_window_string_bytes, &mut stats);
    WindowInfo {
        title,
        origin: w.origin,
        size: w.size,
        active: w.active,
    }
}

fn build_tree_info(
    base: Option<&TreeInfo>,
    raw: Option<&TreeInfo>,
    lim: &Limits,
    stats: &mut ApplyStats,
) -> Result<TreeInfo, UpdateError> {
    if let Some(t) = raw {
        if t.id.0 == crate::contract::RESERVED_TREE_ID {
            return Err(UpdateError::ReservedTreeId(t.id.0));
        }
        if let Some(s) = t.scale
            && (!s.is_finite() || s < lim.min_scale || s > lim.max_scale)
        {
            return Err(UpdateError::InvalidScale(s));
        }
        if let Some(w) = &t.window {
            validate_window(w, lim)?;
        }
    }
    let (Some(b), Some(r)) = (base.or(raw), raw.or(base)) else {
        return Err(UpdateError::MissingTreeInfo);
    };
    let mut cap_claim = |new: Option<String>, old: Option<String>| -> Option<String> {
        match new {
            Some(s) => cap_opt_nonempty(Some(s), lim.max_window_string_bytes, stats),
            None => old,
        }
    };
    let app_name = cap_claim(r.app_name.clone(), base.and_then(|x| x.app_name.clone()));
    let toolkit = cap_claim(r.toolkit.clone(), base.and_then(|x| x.toolkit.clone()));
    let window = match r.window.as_ref() {
        Some(w) => Some(clean_window(w, lim)),
        None => base.and_then(|x| x.window.clone()),
    };
    Ok(TreeInfo {
        id: r.id,
        root: r.root,
        app_name,
        toolkit,
        window,
        scale: r.scale.or(b.scale),
        full: r.full,
    })
}

fn clean_text(mut t: TextData, lim: &Limits, stats: &mut ApplyStats) -> TextData {
    t.value = cap_owned(t.value, lim.max_text_bytes, stats);
    let len = t.scalar_len();

    if let Some(ws) = t.word_starts.as_mut() {
        for off in ws.iter_mut() {
            if *off > len {
                *off = len;
                stats.clamped_offsets = stats.clamped_offsets.saturating_add(1);
            }
        }
    }
    if let Some(c) = t.caret.as_mut()
        && *c > len
    {
        *c = len;
        stats.clamped_offsets = stats.clamped_offsets.saturating_add(1);
    }

    let total = t.selections.len();
    if total > lim.max_selections {
        t.selections.truncate(lim.max_selections);
        stats.truncated_selections = stats
            .truncated_selections
            .saturating_add(u32::try_from(total - lim.max_selections).unwrap_or(u32::MAX));
    }
    let mut ranges: Vec<std::ops::Range<u32>> = Vec::with_capacity(t.selections.len());
    for mut r in t.selections.drain(..) {
        if r.start > r.end {
            stats.malformed_selections = stats.malformed_selections.saturating_add(1);
            continue;
        }
        if r.start > len {
            r.start = len;
            stats.clamped_offsets = stats.clamped_offsets.saturating_add(1);
        }
        if r.end > len {
            r.end = len;
            stats.clamped_offsets = stats.clamped_offsets.saturating_add(1);
        }
        if r.start > r.end {
            stats.malformed_selections = stats.malformed_selections.saturating_add(1);
            continue;
        }
        ranges.push(r);
    }
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut last_end = 0u32;
    let mut clean_ranges = Vec::with_capacity(ranges.len());
    for r in ranges {
        if r.start < last_end {
            stats.malformed_selections = stats.malformed_selections.saturating_add(1);
            continue;
        }
        last_end = r.end;
        clean_ranges.push(r);
    }
    t.selections = clean_ranges;

    if let Some(lines) = t.lines.take() {
        let total = lines.len();
        let mut out = Vec::with_capacity(total.min(lim.max_text_lines));
        for (i, mut line) in lines.into_iter().enumerate() {
            if i >= lim.max_text_lines {
                stats.truncated_lines = stats
                    .truncated_lines
                    .saturating_add(u32::try_from(total - i).unwrap_or(u32::MAX));
                break;
            }
            if line.range.start > line.range.end {
                stats.malformed_lines = stats.malformed_lines.saturating_add(1);
                continue;
            }
            if line.range.start > len {
                line.range.start = len;
                stats.clamped_offsets = stats.clamped_offsets.saturating_add(1);
            }
            if line.range.end > len {
                line.range.end = len;
                stats.clamped_offsets = stats.clamped_offsets.saturating_add(1);
            }
            if line.range.start > line.range.end {
                stats.malformed_lines = stats.malformed_lines.saturating_add(1);
                continue;
            }
            line.text = cap_owned(line.text, lim.max_value_text_bytes, stats);
            line.bounds = line.bounds.and_then(|b| clean_rect(b, lim, stats));
            out.push(TextLine {
                range: line.range,
                text: line.text,
                bounds: line.bounds,
            });
        }
        t.lines = Some(out);
    }
    t
}

fn clean_props(mut p: NodeProps, lim: &Limits, stats: &mut ApplyStats) -> NodeProps {
    p.keyshortcuts = cap_opt_nonempty(p.keyshortcuts.take(), lim.max_keyshortcut_bytes, stats);
    p.placeholder = cap_opt_nonempty(p.placeholder.take(), lim.max_placeholder_bytes, stats);
    p.role_description = cap_opt_nonempty(
        p.role_description.take(),
        lim.max_role_description_bytes,
        stats,
    );
    p.value_text = cap_opt_nonempty(p.value_text.take(), lim.max_value_text_bytes, stats);
    if matches!(p.level, Some(0)) {
        p.level = None;
        stats.malformed_properties = stats.malformed_properties.saturating_add(1);
    } else if let Some(n) = p.level
        && n > 255
    {
        p.level = Some(255);
        stats.malformed_properties = stats.malformed_properties.saturating_add(1);
    }
    if matches!(p.pos_in_set, Some(0)) {
        p.pos_in_set = None;
        stats.malformed_properties = stats.malformed_properties.saturating_add(1);
    }
    if matches!(p.set_size, Some(0)) {
        p.set_size = None;
    }
    for span in [&mut p.row_span, &mut p.column_span] {
        if matches!(*span, Some(0)) {
            *span = Some(1);
            stats.malformed_properties = stats.malformed_properties.saturating_add(1);
        }
    }
    p
}

fn clean_actions(actions: Vec<String>, lim: &Limits, stats: &mut ApplyStats) -> Vec<String> {
    let total = actions.len();
    let mut out = Vec::with_capacity(total.min(lim.max_actions_per_node));
    for (i, a) in actions.into_iter().enumerate() {
        if i >= lim.max_actions_per_node {
            stats.truncated_actions = stats
                .truncated_actions
                .saturating_add(u32::try_from(total - i).unwrap_or(u32::MAX));
            break;
        }
        let capped = cap_owned(a, lim.max_action_bytes, stats);
        if capped.is_empty() {
            continue;
        }
        let norm = if is_known_action(&capped) {
            capped
        } else {
            stats.unknown_actions = stats.unknown_actions.saturating_add(1);
            if capped.starts_with(CUSTOM_ACTION_PREFIX) {
                capped
            } else {
                let prefixed = format!("{CUSTOM_ACTION_PREFIX}{capped}");
                cap_owned(prefixed, lim.max_action_bytes, stats)
            }
        };
        if norm.starts_with(CUSTOM_ACTION_PREFIX) {
            stats.custom_actions = stats.custom_actions.saturating_add(1);
        }
        out.push(norm);
    }
    out
}

fn clean_node(n: &NodeUpdate, lim: &Limits, stats: &mut ApplyStats) -> CleanNode {
    let before_strings = stats.truncated_strings;
    let before_props = stats.malformed_properties;
    let mut notes = Notes::default();
    let role = cap_str(&n.role, lim.max_role_bytes, stats);
    let info = role_of(&role);
    if info.unmapped {
        stats.unmapped_roles = stats.unmapped_roles.saturating_add(1);
        notes.add(Notes::UNMAPPED_ENGINE_ROLE);
    }
    if n.states & !KNOWN_STATE_MASK != 0 {
        let unknown = n.states & !KNOWN_STATE_MASK;
        stats.unknown_state_bits = stats
            .unknown_state_bits
            .saturating_add(unknown.count_ones());
    }
    stats.unknown_state_bits = stats
        .unknown_state_bits
        .saturating_add(n.unknown_state_names);
    let states = n.states & KNOWN_STATE_MASK;
    let label = cap_opt_nonempty(n.label.clone(), lim.max_label_bytes, stats);
    let description = cap_opt_nonempty(n.description.clone(), lim.max_description_bytes, stats);
    let accessible_id =
        cap_opt_nonempty(n.accessible_id.clone(), lim.max_accessible_id_bytes, stats);
    let value = match &n.value {
        None => None,
        Some(ValueData::Range {
            current,
            min,
            max,
            step,
        }) => {
            if current.is_finite() && min.is_finite() && max.is_finite() && min <= max {
                let step = match step {
                    Some(s) if s.is_finite() && *s > 0.0 => Some(*s),
                    Some(_) => {
                        stats.malformed_properties = stats.malformed_properties.saturating_add(1);
                        None
                    }
                    None => None,
                };
                Some(ValueData::Range {
                    current: *current,
                    min: *min,
                    max: *max,
                    step,
                })
            } else {
                stats.bad_value = stats.bad_value.saturating_add(1);
                None
            }
        }
        Some(ValueData::Text(s)) => {
            let capped = cap_owned(s.clone(), lim.max_value_text_bytes, stats);
            if capped.is_empty() {
                None
            } else {
                Some(ValueData::Text(capped))
            }
        }
    };
    let bounds = n.bounds.and_then(|b| clean_rect(b, lim, stats));
    let text = n.text.clone().map(|t| clean_text(t, lim, stats));
    let props = clean_props(n.props.clone(), lim, stats);
    let actions = clean_actions(n.actions.clone(), lim, stats);
    if stats.truncated_strings > before_strings {
        notes.add(Notes::TRUNCATED);
    }
    if stats.malformed_properties > before_props {
        notes.add(Notes::MALFORMED_NUMBER);
    }
    CleanNode {
        id: n.id,
        role,
        states,
        label,
        description,
        value,
        bounds,
        children: n.children.clone(),
        actions,
        text,
        props,
        accessible_id,
        notes,
    }
}

fn children_for<'a>(
    id: NodeId,
    cleaned: &'a [CleanNode],
    cleaned_idx: &HashMap<NodeId, usize>,
    prev: Option<&'a Tree>,
) -> Option<&'a [NodeId]> {
    if let Some(&i) = cleaned_idx.get(&id) {
        cleaned.get(i).map(|c| c.children.as_slice())
    } else {
        prev.and_then(|t| t.nodes.get(&id))
            .map(|s| s.clean.children.as_slice())
    }
}

fn diff_text_changes(
    old: Option<&TextData>,
    new: Option<&TextData>,
) -> (Option<TextDiff>, Option<u32>, bool) {
    let old_value = old.map_or("", |t| t.value.as_str());
    let new_value = new.map_or("", |t| t.value.as_str());
    let diff = diff_text(old_value, new_value);
    let old_caret = old.and_then(|t| t.caret);
    let new_caret = new.and_then(|t| t.caret);
    let caret = if old_caret == new_caret {
        None
    } else {
        new_caret
    };
    let empty: &[std::ops::Range<u32>] = &[];
    let old_sel = old.map_or(empty, |t| t.selections.as_slice());
    let new_sel = new.map_or(empty, |t| t.selections.as_slice());
    let selection = old_sel != new_sel;
    (diff, caret, selection)
}

fn props_states(a: &NodeProps, b: &NodeProps) -> bool {
    a.toggled != b.toggled
        || a.expanded != b.expanded
        || a.multiselectable != b.multiselectable
        || a.invalid != b.invalid
        || a.has_popup != b.has_popup
        || a.secret != b.secret
}

fn props_attrs(a: &NodeProps, b: &NodeProps) -> bool {
    a.orientation != b.orientation
        || a.level != b.level
        || a.pos_in_set != b.pos_in_set
        || a.set_size != b.set_size
        || a.row != b.row
        || a.column != b.column
        || a.row_span != b.row_span
        || a.column_span != b.column_span
        || a.sort != b.sort
        || a.live != b.live
        || a.current != b.current
        || a.keyshortcuts != b.keyshortcuts
        || a.placeholder != b.placeholder
        || a.role_description != b.role_description
        || a.value_text != b.value_text
        || a.name_from != b.name_from
}

#[derive(Copy, Clone)]
struct WorkBudget {
    deadline: Option<Instant>,
}

impl WorkBudget {
    fn unbounded() -> WorkBudget {
        WorkBudget { deadline: None }
    }

    fn bounded(deadline: Option<Instant>) -> WorkBudget {
        WorkBudget { deadline }
    }

    fn check(self) -> Result<(), UpdateError> {
        if let Some(deadline) = self.deadline
            && Instant::now() >= deadline
        {
            return Err(UpdateError::WorkBudgetExceeded);
        }
        Ok(())
    }

    fn tick(self, step: usize) -> Result<(), UpdateError> {
        if step.is_multiple_of(64) {
            self.check()
        } else {
            Ok(())
        }
    }
}

fn clean_is_secret(c: &CleanNode) -> bool {
    role_of(&c.role).secret || c.props.secret == Some(true)
}

fn clean_is_modal_dialog(c: &CleanNode) -> bool {
    role_of(&c.role).role == Role::Dialog && c.states & crate::contract::STATE_MODAL != 0
}

fn text_data_bytes(t: &TextData) -> usize {
    let lines = t.lines.as_ref().map_or(0, |lines| {
        lines
            .iter()
            .fold(0usize, |n, l| n.saturating_add(l.text.len()))
    });
    t.value.len().saturating_add(lines)
}

fn clean_text_bytes(c: &CleanNode) -> usize {
    c.text.as_ref().map_or(0, text_data_bytes)
}

/// Whether any reachable descendant (including `start`) is an explicit secret node.
fn subtree_contains_secret<'a, F>(
    start: NodeId,
    get_clean: &F,
    budget: &mut WorkBudget,
) -> Result<bool, UpdateError>
where
    F: Fn(NodeId) -> Option<&'a CleanNode>,
{
    let mut stack = vec![start];
    let mut seen: HashSet<NodeId> = HashSet::new();
    let mut steps = 0usize;
    while let Some(id) = stack.pop() {
        steps += 1;
        budget.tick(steps)?;
        if !seen.insert(id) {
            continue;
        }
        let Some(c) = get_clean(id) else {
            continue;
        };
        if clean_is_secret(c) {
            return Ok(true);
        }
        for &child in &c.children {
            stack.push(child);
        }
    }
    Ok(false)
}

/// Secret classification for an announcement target (X-1/X-5/X-6, fail-closed): the node is
/// or has a secret ancestor, or sits under a modal dialog whose subtree holds a secret node.
fn node_is_secret_target<'a, F, P>(
    id: NodeId,
    get_clean: &F,
    parent_of: &P,
    budget: &mut WorkBudget,
) -> Result<bool, UpdateError>
where
    F: Fn(NodeId) -> Option<&'a CleanNode>,
    P: Fn(NodeId) -> Option<NodeId>,
{
    if let Some(c) = get_clean(id) {
        if clean_is_secret(c) {
            return Ok(true);
        }
        if clean_is_modal_dialog(c) && subtree_contains_secret(id, get_clean, budget)? {
            return Ok(true);
        }
    }
    let mut cur = parent_of(id);
    let mut seen: HashSet<NodeId> = HashSet::new();
    let mut steps = 0usize;
    while let Some(parent) = cur {
        steps += 1;
        budget.tick(steps)?;
        if !seen.insert(parent) {
            break;
        }
        if let Some(c) = get_clean(parent) {
            if clean_is_secret(c) {
                return Ok(true);
            }
            if clean_is_modal_dialog(c) && subtree_contains_secret(parent, get_clean, budget)? {
                return Ok(true);
            }
        }
        cur = parent_of(parent);
    }
    Ok(false)
}

fn announcement_of(
    old: &CleanNode,
    new: &CleanNode,
    lim: &Limits,
    secret_target: bool,
    stats: &mut ApplyStats,
) -> Option<(String, gorca_model::event::Politeness)> {
    let live = new.props.live?;
    let politeness = match live.politeness {
        LivePoliteness::Off => return None,
        LivePoliteness::Polite => gorca_model::event::Politeness::Polite,
        LivePoliteness::Assertive => gorca_model::event::Politeness::Assertive,
    };
    let old_text = old.text.as_ref().map_or("", |t| t.value.as_str());
    let new_text = new.text.as_ref().map_or("", |t| t.value.as_str());
    let label_changed = old.label != new.label;
    let text_changed = old_text != new_text;
    if !label_changed && !text_changed {
        return None;
    }
    let present = if label_changed {
        new.label.as_ref().is_some_and(|s| !s.is_empty())
    } else {
        !new_text.is_empty()
    };
    if !present {
        return None;
    }
    if secret_target {
        stats.announcements_withheld = stats.announcements_withheld.saturating_add(1);
        return None;
    }
    let candidate = if label_changed {
        new.label.clone()
    } else {
        Some(new_text.to_owned())
    }?;
    let capped = cap_owned(candidate, lim.max_description_bytes, stats);
    if capped.is_empty() {
        None
    } else {
        Some((capped, politeness))
    }
}

/// Fast path for a non-structural incremental update: every updated node already exists and
/// keeps its child list, no node is removed and the root is unchanged. Work and allocation are
/// proportional to `update.nodes`, not to the size of the tree (M19-5).
impl TreeState {
    fn apply_fast_nonstructural<'a>(
        &'a self,
        update: &TreeUpdate,
        lim: &Limits,
        tree_id: TreeId,
        info: TreeInfo,
        prev_tree: &'a Tree,
        budget: &mut WorkBudget,
    ) -> Result<(Applied, PlanDelta), UpdateError> {
        let root = info.root;
        let old_focus = prev_tree.focus;
        if let Some(f) = update.focus
            && !prev_tree.nodes.contains_key(&f)
        {
            return Err(UpdateError::FocusNotLive(f));
        }
        let mut stats = ApplyStats::default();
        let mut updates: Vec<(LocalId, NodeId, CleanNode)> = Vec::with_capacity(update.nodes.len());
        let mut new_tree_text = prev_tree.text_bytes.cast_signed();
        for (i, n) in update.nodes.iter().enumerate() {
            budget.tick(i)?;
            let old = prev_tree
                .nodes
                .get(&n.id)
                .ok_or(UpdateError::InternalState("fast path node missing"))?;
            if old.clean.children != n.children {
                return Err(UpdateError::InternalState("fast path children changed"));
            }
            let clean = clean_node(n, lim, &mut stats);
            let old_bytes = clean_text_bytes(&old.clean).cast_signed();
            let new_bytes = clean_text_bytes(&clean).cast_signed();
            new_tree_text = new_tree_text
                .saturating_sub(old_bytes)
                .saturating_add(new_bytes);
            updates.push((old.local, n.id, clean));
        }
        let new_tree_text_bytes = usize::try_from(new_tree_text)
            .map_err(|_| UpdateError::InternalState("negative text byte count"))?;
        let new_total_text_bytes = self
            .text_bytes
            .saturating_sub(prev_tree.text_bytes)
            .saturating_add(new_tree_text_bytes);
        if new_total_text_bytes > lim.max_total_text_bytes {
            return Err(UpdateError::TooManyTextBytes {
                bytes: new_total_text_bytes,
                max: lim.max_total_text_bytes,
            });
        }
        updates.sort_by_key(|(local, _, _)| *local);
        let by_id: HashMap<NodeId, usize> = updates
            .iter()
            .enumerate()
            .map(|(i, (_, id, _))| (*id, i))
            .collect();
        let get_clean = |id: NodeId| -> Option<&CleanNode> {
            if let Some(&i) = by_id.get(&id) {
                updates.get(i).map(|(_, _, c)| c)
            } else {
                prev_tree.nodes.get(&id).map(|s| &s.clean)
            }
        };
        let parent_of =
            |id: NodeId| -> Option<NodeId> { prev_tree.nodes.get(&id).and_then(|s| s.parent) };

        let mut events: Vec<DerivedEvent> = Vec::new();
        let mut changes: Vec<NodeChange> = Vec::new();
        let mut upserts: Vec<(NodeId, Option<usize>, LocalId, Option<NodeId>)> = Vec::new();
        for (pos, (local, id, new)) in updates.iter().enumerate() {
            budget.tick(pos)?;
            let old_stored = prev_tree
                .nodes
                .get(id)
                .ok_or(UpdateError::InternalState("fast path node missing"))?;
            let old = &old_stored.clean;
            let new_parent_id = old_stored.parent;
            let new_parent_local =
                new_parent_id.and_then(|p| prev_tree.nodes.get(&p).map(|s| s.local));
            let old_parent_local = new_parent_local;

            let mut mask = PropMask::empty();
            let mut children_changed = false;
            let mut record_changed = old != new;

            if old.label != new.label {
                mask |= PropMask::NAME;
            }
            if old.description != new.description {
                mask |= PropMask::DESCRIPTION;
            }
            if old.role != new.role {
                mask |= PropMask::ROLE | PropMask::STATES;
            }
            if old.states != new.states
                || props_states(&old.props, &new.props)
                || old.role != new.role
            {
                mask |= PropMask::STATES;
            }
            if old.value != new.value {
                mask |= PropMask::VALUE;
            }
            if old.bounds != new.bounds {
                mask |= PropMask::BOUNDS;
            }
            if old.accessible_id != new.accessible_id {
                mask |= PropMask::ACCESSIBLE_ID;
            }
            if props_attrs(&old.props, &new.props) || old.actions != new.actions {
                mask |= PropMask::ATTRS;
            }
            if old.children != new.children {
                mask |= PropMask::CHILDREN;
                children_changed = true;
            }
            let (text_diff, caret_moved, selection_changed) =
                diff_text_changes(old.text.as_ref(), new.text.as_ref());
            if text_diff.is_some() || caret_moved.is_some() || selection_changed {
                record_changed = true;
            }
            let live_maybe = new
                .props
                .live
                .is_some_and(|l| l.politeness != LivePoliteness::Off)
                && (old.label != new.label
                    || old.text.as_ref().map_or("", |t| t.value.as_str())
                        != new.text.as_ref().map_or("", |t| t.value.as_str()));
            let secret_target = if live_maybe {
                node_is_secret_target(*id, &get_clean, &parent_of, budget)?
            } else {
                false
            };
            let announcement = announcement_of(old, new, lim, secret_target, &mut stats);
            if old_stored.parent != new_parent_id {
                mask |= PropMask::PARENT;
                record_changed = true;
            }
            if record_changed || !mask.is_empty() {
                stats.nodes_updated = stats.nodes_updated.saturating_add(1);
                changes.push(NodeChange {
                    id: *id,
                    local: *local,
                    kind: NodeChangeKind::Updated,
                    changed: mask,
                    parent: new_parent_local,
                    old_parent: old_parent_local,
                });
                let prop_mask = mask & !PropMask::CHILDREN;
                if !prop_mask.is_empty() {
                    events.push(DerivedEvent::PropertiesChanged {
                        node: *local,
                        mask: prop_mask,
                    });
                }
                if let Some(delta) = text_diff {
                    events.push(DerivedEvent::TextChanged {
                        node: *local,
                        delta,
                    });
                }
                if let Some(offset) = caret_moved {
                    events.push(DerivedEvent::CaretMoved {
                        node: *local,
                        offset,
                    });
                }
                if selection_changed {
                    events.push(DerivedEvent::SelectionChanged { node: *local });
                }
                if children_changed {
                    events.push(DerivedEvent::ChildrenChanged { node: *local });
                }
                if let Some((text, politeness)) = announcement {
                    events.push(DerivedEvent::Announcement {
                        node: *local,
                        text,
                        politeness,
                    });
                }
                if record_changed {
                    upserts.push((*id, Some(pos), *local, new_parent_id));
                } else if old_stored.parent != new_parent_id {
                    upserts.push((*id, None, *local, new_parent_id));
                }
            }
        }
        if old_focus != update.focus {
            let focus_local = match update.focus {
                Some(f) => prev_tree.nodes.get(&f).map(|s| s.local),
                None => None,
            };
            if update.focus.is_some() && focus_local.is_none() {
                return Err(UpdateError::InternalState("focus has no LocalId"));
            }
            events.push(DerivedEvent::FocusChanged {
                tree: tree_id,
                node: focus_local,
            });
        }
        let focus_local = match update.focus {
            Some(f) => prev_tree.nodes.get(&f).map(|s| s.local),
            None => None,
        };
        let root_local = prev_tree
            .nodes
            .get(&root)
            .map(|s| s.local)
            .ok_or(UpdateError::InternalState("root has no LocalId"))?;
        let applied = Applied {
            tree: tree_id,
            full: false,
            root,
            root_local,
            focus: update.focus,
            focus_local,
            nodes: changes,
            removed: Vec::new(),
            events,
            stats,
        };
        let cleaned: Vec<CleanNode> = updates.into_iter().map(|(_, _, c)| c).collect();
        let delta = PlanDelta {
            tree: tree_id,
            info,
            root,
            focus: update.focus,
            cleaned,
            upserts,
            removed: Vec::new(),
            local_add: Vec::new(),
            pair_remove: Vec::new(),
            next_serial: self.interner.next_serial(),
            text_bytes: new_tree_text_bytes,
            total_text_bytes: new_total_text_bytes,
        };
        Ok((applied, delta))
    }
}

fn plan(
    prev: &TreeState,
    update: &TreeUpdate,
    lim: &Limits,
    deadline: Option<Instant>,
) -> Result<(Applied, PlanDelta), UpdateError> {
    let mut budget = WorkBudget::bounded(deadline);
    budget.check()?;
    let mut stats = ApplyStats::default();

    // V-1 frame/update node bound.
    if update.nodes.len() > lim.max_update_nodes {
        return Err(UpdateError::TooManyNodes {
            count: update.nodes.len(),
            max: lim.max_update_nodes,
        });
    }

    // V-2 tree metadata validation.
    if let Some(t) = &update.tree {
        if t.id.0 == crate::contract::RESERVED_TREE_ID {
            return Err(UpdateError::ReservedTreeId(t.id.0));
        }
        if let Some(s) = t.scale
            && (!s.is_finite() || s < lim.min_scale || s > lim.max_scale)
        {
            return Err(UpdateError::InvalidScale(s));
        }
        if let Some(w) = &t.window {
            validate_window(w, lim)?;
        }
    }

    let (tree_id, raw_info, full) = if let Some(t) = &update.tree {
        (t.id, Some(t), t.full)
    } else {
        let id = prev.active.ok_or(UpdateError::MissingTreeInfo)?;
        if !prev.trees.contains_key(&id) {
            return Err(UpdateError::MissingTreeInfo);
        }
        (id, None, false)
    };
    let prev_tree = prev.trees.get(&tree_id);
    if prev_tree.is_none() && raw_info.is_none() {
        return Err(UpdateError::MissingTreeInfo);
    }
    if prev_tree.is_none() && prev.trees.len() >= lim.max_trees {
        return Err(UpdateError::TooManyTrees {
            count: prev.trees.len().saturating_add(1),
            max: lim.max_trees,
        });
    }
    let info = build_tree_info(prev_tree.map(|t| &t.info), raw_info, lim, &mut stats)?;
    let root = info.root;

    // V-3 ids and removals.
    let mut update_ids: HashSet<NodeId> = HashSet::with_capacity(update.nodes.len());
    for (n_i, n) in update.nodes.iter().enumerate() {
        budget.tick(n_i)?;
        if !update_ids.insert(n.id) {
            return Err(UpdateError::DuplicateNodeId(n.id));
        }
        if n.role.trim().eq_ignore_ascii_case("text_run")
            || n.role.trim().eq_ignore_ascii_case("inline_text_box")
        {
            return Err(UpdateError::TextRunNode(n.id));
        }
    }
    let mut removed_set: HashSet<NodeId> = HashSet::with_capacity(update.removed.len());
    for (r_i, id) in update.removed.iter().enumerate() {
        budget.tick(r_i)?;
        if update_ids.contains(id) {
            return Err(UpdateError::RemovedNodePresent(*id));
        }
        removed_set.insert(*id);
    }

    // Non-structural incremental updates avoid rebuilding the whole tree (M19-5).
    let mut fast = prev_tree.is_some() && !full && update.removed.is_empty();
    if fast && let Some(pt) = prev_tree {
        fast = info.root == pt.root;
        for (n_i, n) in update.nodes.iter().enumerate() {
            if !fast {
                break;
            }
            budget.tick(n_i)?;
            fast = pt
                .nodes
                .get(&n.id)
                .is_some_and(|s| s.clean.children == n.children);
        }
    }
    if fast && let Some(pt) = prev_tree {
        return prev.apply_fast_nonstructural(update, lim, tree_id, info, pt, &mut budget);
    }

    // V-3 child references in the update records.
    let mut edge_count: usize = 0;
    for (n_i, n) in update.nodes.iter().enumerate() {
        budget.tick(n_i)?;
        let mut seen: HashSet<NodeId> = HashSet::with_capacity(n.children.len());
        for &c in &n.children {
            if c == n.id {
                return Err(UpdateError::SelfChild(n.id));
            }
            if !seen.insert(c) {
                return Err(UpdateError::DuplicateChild {
                    parent: n.id,
                    child: c,
                });
            }
            let known = update_ids.contains(&c)
                || (!full && prev_tree.is_some_and(|t| t.nodes.contains_key(&c)));
            if !known {
                return Err(UpdateError::UnknownChild {
                    parent: n.id,
                    child: c,
                });
            }
        }
        edge_count = edge_count
            .checked_add(n.children.len())
            .ok_or(UpdateError::TooManyEdges {
                count: usize::MAX,
                max: lim.max_tree_nodes,
            })?;
        if edge_count > lim.max_tree_nodes {
            return Err(UpdateError::TooManyEdges {
                count: edge_count,
                max: lim.max_tree_nodes,
            });
        }
    }

    let mut cleaned: Vec<CleanNode> = Vec::with_capacity(update.nodes.len());
    for (i, n) in update.nodes.iter().enumerate() {
        budget.tick(i)?;
        cleaned.push(clean_node(n, lim, &mut stats));
    }
    let mut cleaned_idx: HashMap<NodeId, usize> = HashMap::with_capacity(cleaned.len());
    for (i, c) in cleaned.iter().enumerate() {
        cleaned_idx.insert(c.id, i);
    }

    // Final live set: full updates replace the tree; incremental updates keep live nodes.
    budget.tick(0)?;
    let mut live_ids: HashSet<NodeId> = if prev_tree.is_none() || full {
        update_ids.clone()
    } else {
        let mut s =
            HashSet::with_capacity(update_ids.len() + prev_tree.map_or(0, |t| t.nodes.len()));
        if let Some(t) = prev_tree {
            s.extend(t.nodes.keys().copied());
        }
        s.extend(update_ids.iter().copied());
        s
    };
    for id in &removed_set {
        live_ids.remove(id);
    }

    // V-3 post-update parents.
    let mut parent_of: HashMap<NodeId, NodeId> = HashMap::with_capacity(live_ids.len());
    for (step, &id) in live_ids.iter().enumerate() {
        budget.tick(step)?;
        let Some(children) = children_for(id, &cleaned, &cleaned_idx, prev_tree) else {
            return Err(UpdateError::InternalState("live node has no record"));
        };
        for &c in children {
            if c == id {
                return Err(UpdateError::SelfChild(id));
            }
            if removed_set.contains(&c) {
                return Err(UpdateError::RemovedStillReferenced {
                    parent: id,
                    child: c,
                });
            }
            if !live_ids.contains(&c) {
                return Err(UpdateError::UnknownChild {
                    parent: id,
                    child: c,
                });
            }
            if let Some(first) = parent_of.insert(c, id) {
                return Err(UpdateError::MultipleParents {
                    child: c,
                    first,
                    second: id,
                });
            }
        }
    }
    if !live_ids.contains(&root) {
        return Err(UpdateError::RootMissing(root));
    }
    if let Some(p) = parent_of.get(&root) {
        let _ = p;
        return Err(UpdateError::RootHasParent(root));
    }

    // V-4 reachability from the root, depth and cycles on the reachable part.
    let mut reachable: HashSet<NodeId> = HashSet::with_capacity(live_ids.len());
    let mut stack: Vec<(NodeId, usize)> = Vec::new();
    let mut reach_steps = 0usize;
    stack.push((root, 0));
    while let Some((id, depth)) = stack.pop() {
        reach_steps += 1;
        budget.tick(reach_steps)?;
        if depth > lim.max_depth {
            return Err(UpdateError::TooDeep {
                depth,
                max: lim.max_depth,
            });
        }
        if !reachable.insert(id) {
            return Err(UpdateError::Cycle(id));
        }
        if reachable.len() > lim.max_tree_nodes {
            return Err(UpdateError::TooManyTreeNodes {
                count: reachable.len(),
                max: lim.max_tree_nodes,
            });
        }
        let Some(children) = children_for(id, &cleaned, &cleaned_idx, prev_tree) else {
            return Err(UpdateError::InternalState("reachable node has no record"));
        };
        for &c in children.iter().rev() {
            if reachable.contains(&c) {
                return Err(UpdateError::Cycle(c));
            }
            stack.push((c, depth.saturating_add(1)));
        }
    }

    // App-wide live node bound (per tree already checked above).
    let total_nodes = prev
        .node_count_total()
        .saturating_sub(prev_tree.map_or(0, |t| t.nodes.len()))
        .saturating_add(reachable.len());
    if total_nodes > lim.max_total_nodes {
        return Err(UpdateError::TooManyTotalNodes {
            count: total_nodes,
            max: lim.max_total_nodes,
        });
    }

    // V-4 any cycle in an unreachable component also rejects the frame.
    let mut color: HashMap<NodeId, u8> = HashMap::new();
    for (step, &start) in live_ids.iter().enumerate() {
        budget.tick(step)?;
        if reachable.contains(&start) || color.get(&start).copied() == Some(2) {
            continue;
        }
        let mut path: Vec<NodeId> = Vec::new();
        let mut cur = Some(start);
        while let Some(id) = cur {
            if reachable.contains(&id) {
                break;
            }
            match color.get(&id).copied() {
                Some(1) => return Err(UpdateError::Cycle(id)),
                Some(2) => break,
                _ => {}
            }
            color.insert(id, 1);
            path.push(id);
            cur = parent_of.get(&id).copied();
        }
        for id in path {
            color.insert(id, 2);
        }
    }

    // Nodes of the previous tree that are no longer reachable.
    let mut removed_prev: Vec<(NodeId, LocalId, Option<NodeId>)> = Vec::new();
    if let Some(t) = prev_tree {
        for (step, (&id, s)) in t.nodes.iter().enumerate() {
            budget.tick(step)?;
            if !reachable.contains(&id) {
                removed_prev.push((id, s.local, s.parent));
            }
        }
    }
    removed_prev.sort_by_key(|(_, l, _)| *l);

    // Identity interning: existing pairs keep their LocalId; fresh pairs get the next serial.
    let mut local_of: HashMap<NodeId, LocalId> = HashMap::with_capacity(reachable.len());
    if let Some(t) = prev_tree {
        for (step, &id) in reachable.iter().enumerate() {
            budget.tick(step)?;
            if let Some(s) = t.nodes.get(&id) {
                local_of.insert(id, s.local);
            }
        }
    }
    let mut next_serial = prev.interner.next_serial();
    let mut local_add: Vec<(TreeId, NodeId, LocalId)> = Vec::new();
    for (step, c) in cleaned.iter().enumerate() {
        budget.tick(step)?;
        if reachable.contains(&c.id) && !local_of.contains_key(&c.id) {
            if let Some(local) = prev.interner.lookup(tree_id, c.id) {
                local_of.insert(c.id, local);
                continue;
            }
            if next_serial == 0 {
                next_serial = 1;
            }
            let next = next_serial
                .checked_add(1)
                .ok_or(UpdateError::IdentitySpaceExhausted)?;
            let local = LocalId(next_serial);
            next_serial = next;
            local_of.insert(c.id, local);
            local_add.push((tree_id, c.id, local));
        }
    }
    let local_for = |id: NodeId| -> Result<LocalId, UpdateError> {
        local_of
            .get(&id)
            .copied()
            .ok_or(UpdateError::InternalState("reachable node has no LocalId"))
    };
    let root_local = local_for(root)?;

    // Total live text bytes of the post-update target tree (global app cap).
    let mut new_tree_text_bytes = 0usize;
    for (step, &id) in reachable.iter().enumerate() {
        budget.tick(step)?;
        if let Some(&idx) = cleaned_idx.get(&id) {
            if let Some(c) = cleaned.get(idx) {
                new_tree_text_bytes = new_tree_text_bytes.saturating_add(clean_text_bytes(c));
            }
        } else if let Some(s) = prev_tree.and_then(|t| t.nodes.get(&id)) {
            new_tree_text_bytes = new_tree_text_bytes.saturating_add(clean_text_bytes(&s.clean));
        }
    }
    let new_total_text_bytes = prev
        .text_bytes
        .saturating_sub(prev_tree.map_or(0, |t| t.text_bytes))
        .saturating_add(new_tree_text_bytes);
    if new_total_text_bytes > lim.max_total_text_bytes {
        return Err(UpdateError::TooManyTextBytes {
            bytes: new_total_text_bytes,
            max: lim.max_total_text_bytes,
        });
    }

    // Deterministic change/event order: final nodes sorted by LocalId.
    let mut final_nodes: Vec<(LocalId, NodeId)> = Vec::with_capacity(reachable.len());
    for (step, id) in reachable.iter().enumerate() {
        budget.tick(step)?;
        final_nodes.push((local_for(*id)?, *id));
    }
    final_nodes.sort_by_key(|(l, _)| *l);

    let mut events: Vec<DerivedEvent> = Vec::new();
    let mut children_seen: HashSet<LocalId> = HashSet::new();
    let mut changes: Vec<NodeChange> = Vec::new();
    let mut upserts: Vec<(NodeId, Option<usize>, LocalId, Option<NodeId>)> = Vec::new();

    let tree_added = prev_tree.is_none();
    if tree_added {
        events.push(DerivedEvent::TreeAdded {
            tree: tree_id,
            root: root_local,
        });
        push_children(&mut events, &mut children_seen, APP_ROOT_LOCAL);
    } else if prev_tree.is_some_and(|t| t.root != root) {
        push_children(&mut events, &mut children_seen, APP_ROOT_LOCAL);
    }

    let get_clean_for_secret = |id: NodeId| -> Option<&CleanNode> {
        if let Some(&i) = cleaned_idx.get(&id) {
            cleaned.get(i)
        } else {
            prev_tree.and_then(|t| t.nodes.get(&id)).map(|s| &s.clean)
        }
    };
    let parent_link = |id: NodeId| -> Option<NodeId> { parent_of.get(&id).copied() };

    for (step, (local, id)) in final_nodes.into_iter().enumerate() {
        budget.tick(step)?;
        let old_stored = prev_tree.and_then(|t| t.nodes.get(&id));
        let new_idx = cleaned_idx.get(&id).copied();
        let new_clean = new_idx.and_then(|i| cleaned.get(i));
        let new_parent_id = parent_of.get(&id).copied();
        let new_parent_local = match new_parent_id {
            Some(p) => Some(local_for(p)?),
            None => None,
        };
        let old_parent_id = old_stored.and_then(|s| s.parent);
        let old_parent_local =
            old_parent_id.and_then(|p| prev_tree.and_then(|t| t.nodes.get(&p)).map(|s| s.local));

        let Some(old) = old_stored else {
            // A node first seen in this update (or a new pair after removal).
            let idx = new_idx.ok_or(UpdateError::InternalState(
                "added node has no cleaned record",
            ))?;
            changes.push(NodeChange {
                id,
                local,
                kind: NodeChangeKind::Added,
                changed: PropMask::ALL,
                parent: new_parent_local,
                old_parent: None,
            });
            upserts.push((id, Some(idx), local, new_parent_id));
            stats.nodes_added = stats.nodes_added.saturating_add(1);
            continue;
        };

        let mut mask = PropMask::empty();
        let mut text_diff: Option<TextDiff> = None;
        let mut caret_moved: Option<u32> = None;
        let mut selection_changed = false;
        let mut announcement: Option<(String, gorca_model::event::Politeness)> = None;
        let mut children_changed = false;
        let mut record_changed = false;

        if let Some(new) = new_clean {
            record_changed = old.clean != *new;
            if old.clean.label != new.label {
                mask |= PropMask::NAME;
            }
            if old.clean.description != new.description {
                mask |= PropMask::DESCRIPTION;
            }
            if old.clean.role != new.role {
                mask |= PropMask::ROLE | PropMask::STATES;
            }
            if old.clean.states != new.states
                || props_states(&old.clean.props, &new.props)
                || old.clean.role != new.role
            {
                mask |= PropMask::STATES;
            }
            if old.clean.value != new.value {
                mask |= PropMask::VALUE;
            }
            if old.clean.bounds != new.bounds {
                mask |= PropMask::BOUNDS;
            }
            if old.clean.accessible_id != new.accessible_id {
                mask |= PropMask::ACCESSIBLE_ID;
            }
            if props_attrs(&old.clean.props, &new.props) || old.clean.actions != new.actions {
                mask |= PropMask::ATTRS;
            }
            if old.clean.children != new.children {
                mask |= PropMask::CHILDREN;
                children_changed = true;
            }
            let (td, caret, sel) = diff_text_changes(old.clean.text.as_ref(), new.text.as_ref());
            text_diff = td;
            caret_moved = caret;
            selection_changed = sel;
            if text_diff.is_some() || caret_moved.is_some() || selection_changed {
                record_changed = true;
            }
            let live_maybe = new
                .props
                .live
                .is_some_and(|l| l.politeness != LivePoliteness::Off)
                && (old.clean.label != new.label
                    || old.clean.text.as_ref().map_or("", |t| t.value.as_str())
                        != new.text.as_ref().map_or("", |t| t.value.as_str()));
            let secret_target = if live_maybe {
                node_is_secret_target(id, &get_clean_for_secret, &parent_link, &mut budget)?
            } else {
                false
            };
            announcement = announcement_of(&old.clean, new, lim, secret_target, &mut stats);
        }
        if old.parent != new_parent_id {
            mask |= PropMask::PARENT;
            record_changed = true;
        }

        if record_changed || !mask.is_empty() {
            stats.nodes_updated = stats.nodes_updated.saturating_add(1);
            changes.push(NodeChange {
                id,
                local,
                kind: NodeChangeKind::Updated,
                changed: mask,
                parent: new_parent_local,
                old_parent: old_parent_local,
            });
            let prop_mask = mask & !PropMask::CHILDREN;
            if !prop_mask.is_empty() {
                events.push(DerivedEvent::PropertiesChanged {
                    node: local,
                    mask: prop_mask,
                });
            }
            if let Some(delta) = text_diff {
                events.push(DerivedEvent::TextChanged { node: local, delta });
            }
            if let Some(offset) = caret_moved {
                events.push(DerivedEvent::CaretMoved {
                    node: local,
                    offset,
                });
            }
            if selection_changed {
                events.push(DerivedEvent::SelectionChanged { node: local });
            }
            if children_changed {
                push_children(&mut events, &mut children_seen, local);
            }
            if let Some((text, politeness)) = announcement {
                events.push(DerivedEvent::Announcement {
                    node: local,
                    text,
                    politeness,
                });
            }
            match new_idx {
                Some(idx) if record_changed => {
                    upserts.push((id, Some(idx), local, new_parent_id));
                }
                _ if old.parent != new_parent_id => {
                    upserts.push((id, None, local, new_parent_id));
                }
                _ => {}
            }
        }
    }

    // Tombstones and their parent's ChildrenChanged.
    let mut removed_out: Vec<RemovedNode> = Vec::with_capacity(removed_prev.len());
    let mut pair_remove: Vec<(TreeId, NodeId)> = Vec::with_capacity(removed_prev.len());
    for (step, &(id, local, old_parent)) in removed_prev.iter().enumerate() {
        budget.tick(step)?;
        let reason = if removed_set.contains(&id) {
            RemoveReason::Explicit
        } else if full && !update_ids.contains(&id) {
            RemoveReason::FullReplace
        } else {
            RemoveReason::Unreachable
        };
        let parent_local =
            old_parent.and_then(|p| prev_tree.and_then(|t| t.nodes.get(&p)).map(|s| s.local));
        removed_out.push(RemovedNode {
            tree: tree_id,
            id,
            local,
            parent: parent_local,
            reason,
        });
        events.push(DerivedEvent::NodeRemoved { node: local });
        if let Some(p_id) = old_parent
            && reachable.contains(&p_id)
            && let Some(p_local) = local_of.get(&p_id).copied()
        {
            push_children(&mut events, &mut children_seen, p_local);
        }
        stats.nodes_removed = stats.nodes_removed.saturating_add(1);
        pair_remove.push((tree_id, id));
    }

    // V-5 focus.
    let old_focus = prev_tree.and_then(|t| t.focus);
    if let Some(f) = update.focus
        && !reachable.contains(&f)
    {
        return Err(UpdateError::FocusNotLive(f));
    }
    if old_focus != update.focus {
        let focus_local = match update.focus {
            Some(f) => Some(local_for(f)?),
            None => None,
        };
        events.push(DerivedEvent::FocusChanged {
            tree: tree_id,
            node: focus_local,
        });
    }
    let focus_local = match update.focus {
        Some(f) => Some(local_for(f)?),
        None => None,
    };

    let applied = Applied {
        tree: tree_id,
        full,
        root,
        root_local,
        focus: update.focus,
        focus_local,
        nodes: changes,
        removed: removed_out,
        events,
        stats,
    };
    let delta = PlanDelta {
        tree: tree_id,
        info,
        root,
        focus: update.focus,
        cleaned,
        upserts,
        removed: removed_prev.iter().map(|(id, _, _)| *id).collect(),
        local_add,
        pair_remove,
        next_serial,
        text_bytes: new_tree_text_bytes,
        total_text_bytes: new_total_text_bytes,
    };
    Ok((applied, delta))
}

/// The contract version constant re-exported for connivance in tests and the connector.
pub fn contract_version() -> u16 {
    CONTRACT_VERSION
}
