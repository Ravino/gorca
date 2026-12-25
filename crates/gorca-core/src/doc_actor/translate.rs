// SPDX-License-Identifier: GPL-3.0-or-later
//! The translator: a settled batch of `DocDelta`s becomes `DocOp`s on the document mirror
//! (browse-mode design section 4.2, TR-1 to TR-6).
//!
//! The batch is first *collected* (upserts, child lists, removals, text edits), then applied in a
//! fixed order that never depends on the order the source emitted:
//!
//! 1. `Reset`: a new document in the same arena. The root node stays; its old children are
//!    detached by the first `SyncChildren` and reaped at the end, so every old id becomes `Gone`.
//! 2. Child lists whose parent is in the mirror become one `SyncChildren` each. New nodes are
//!    assembled bottom-up into [`SubtreeSpec`] forests first (TR-2): a 100k-node first block is one
//!    bulk build, not 100k inserts. A listed id with no upsert yet becomes a placeholder
//!    (`Role::Unknown`, TR-3) that a later upsert fills in place.
//! 3. Removals detach subtrees that no list kept.
//! 4. Property and text changes of known nodes (`SetProps`, `SetText`).
//! 5. Block breaks (FT-4) are recomputed for every parent whose child list or whose children's
//!    block-ness changed, and object markers (FT-6) for the touched nodes and their ancestors.
//! 6. Everything still detached is reaped; the source's ids and transport keys of the dead
//!    nodes leave the maps (TR-4 without the grace, which is M7b).
//!
//! The translator never trusts the source (SL-3): a rejected op aborts the batch, the maps are
//! rebuilt from the mirror, and the actor asks the source for a rebuild.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::fuse::SemLookup;
use gorca_doc::web::{
    Cat, ChildSpec, DocError, DocOp, DocWriter, NodeData, NodeFlags, NodeSpec, PropsPatch,
    SrcBasis, SubtreeSpec, WebDoc,
};
use gorca_model::sem::{
    Check, Group, NameFrom, ProvCode, SemEntry, SemFlags, SemRole, Semantics, TrustTier,
};
use gorca_model::synth::{
    MAX_SYNTH_DEPTH, MAX_SYNTH_NODES, MAX_VGROUPS_PER_OWNER, SynthInfo, SynthKey, SynthKind,
    SynthPlan, SynthRole, checkable_name, checkable_state, is_native_checkable_role,
};
use gorca_model::{DocDelta, DocNodeId, LocalId, SrcNode, SrcNodeId, TextEdit};

use gorca_doc_source_api::limits::{
    MAX_CHILDREN, MAX_DOC_NODES, MAX_NODE_TEXT_BYTES, MAX_PENDING_IDS as MAX_PENDING,
};

/// Text cut at [`MAX_NODE_TEXT_BYTES`], process wide (text clipping happens in free functions).
static TEXT_CLIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Clip a node's text to the cap; the original `Arc` is reused when nothing is cut.
fn clip_arc(t: Option<&Arc<str>>) -> Option<Arc<str>> {
    match t {
        Some(a) if a.len() > MAX_NODE_TEXT_BYTES => {
            TEXT_CLIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut s = a.to_string();
            gorca_doc_source_api::limits::clip_text(&mut s, MAX_NODE_TEXT_BYTES);
            Some(Arc::from(s))
        }
        other => other.cloned(),
    }
}
/// Source ids of the mirrored ancestors of `id`, nearest first, up to the ADR-0028 observed
/// subtree depth (8). Used to re-resolve virtual actions on hosts whose descendant changed.
fn ancestor_srcs(doc: &WebDoc, id: DocNodeId) -> Vec<SrcNodeId> {
    let mut out = Vec::new();
    let mut cur = doc.parent(id);
    for _ in 0..8 {
        let Some(n) = cur else { break };
        if let Some(src) = doc.node(n).and_then(|v| v.data).and_then(|m| m.src) {
            out.push(src);
        }
        cur = doc.parent(n);
    }
    out
}

/// Deepest node the mirror keeps (a page nests a few dozen levels; 512 is far beyond any real
/// one). Deeper content is cut and counted, never recursed into.
pub const MAX_DEPTH: u32 = gorca_doc_source_api::limits::MAX_DEPTH;

/// Touched nodes reported per batch.
const TOUCHED_CAP: usize = 8192;

/// What a batch changed, for the actor (join table, notices).
#[derive(Debug, Default)]
pub struct BatchOutcome {
    /// Transport keys that now name a node: insert after the publish (JN-1).
    pub join_add: Vec<(LocalId, DocNodeId)>,
    /// Transport keys whose node left the mirror.
    pub join_del: Vec<LocalId>,
    pub created: usize,
    pub removed: usize,
    /// The batch started a new document (`Reset`).
    pub reset: bool,
    /// Nodes the batch created, changed or whose child list it changed (capped), for the
    /// live-region tracker.
    pub touched: Vec<DocNodeId>,
    /// The batch changed the input policy of some node (set, changed or withdrawn, ADR-0032): a
    /// publish that carries nothing else is still news to the Reader, because the keys it
    /// releases to the page follow the policy.
    pub policy_changed: bool,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TranslatorStats {
    pub batches: u64,
    pub rejected: u64,
    pub placeholders: u64,
    pub orphans_dropped: u64,
    /// Nodes cut by the depth, fan-out, node-count or pending-list caps.
    pub truncated: u64,
    /// Texts cut at the per-node byte cap (process wide).
    pub text_clipped: u64,
    /// Synthetic container declarations refused by an SN-6 bound (owner 64 or node 256).
    pub structure_limit: u64,
}

#[derive(Debug, Default)]
pub struct Translator {
    by_src: HashMap<SrcNodeId, DocNodeId>,
    orphans: HashMap<SrcNodeId, SrcNode>,
    deferred: HashMap<SrcNodeId, Vec<SrcNodeId>>,
    stats: TranslatorStats,
    /// The step of the batch being applied (for the log when the mirror rejects an op).
    stage: &'static str,
    /// Nodes whose U+FFFC text is an anchor this translator made for a name (not text the
    /// source gave): only these are taken back when the node stops qualifying.
    anchored: HashSet<DocNodeId>,
    /// Source ids of nodes whose spec already carried the anchor when it was built (they are
    /// recorded in `anchored` once the mirror assigns their ids).
    pending_anchors: Vec<SrcNodeId>,
    /// RL-3 churn attribution (ADR-0030): a scroll or focus move happened within 300 ms of this
    /// batch (`set_churn_gate`), so an end-of-list membership change marks the list suspect.
    gate_scroll: bool,
    gate_focus: Option<DocNodeId>,
    /// Last observed child list of each source parent (needed to re-resolve synthetic containers
    /// without touching the mirror's synthetic levels).
    src_children: HashMap<SrcNodeId, Vec<SrcNodeId>>,
    /// Live synthetic containers, keyed by their declaration identity.
    synth: HashMap<SynthKey, SynthEntry>,
    /// Synthetic containers declared on each observed parent (mirror id; nesting included).
    synth_by_parent: HashMap<DocNodeId, Vec<SynthKey>>,
    /// Live synthetic buttons, keyed like containers (anchor = host source id).
    buttons: HashMap<SynthKey, ButtonEntry>,
    /// Synthetic buttons per observed host, in the action order.
    buttons_by_host: HashMap<DocNodeId, Vec<SynthKey>>,
    /// Live synthetic checkable controls, keyed like buttons.
    checkables: HashMap<SynthKey, CheckableEntry>,
    /// Synthetic checkables per observed host (at most one).
    checkables_by_host: HashMap<DocNodeId, Vec<SynthKey>>,
    /// X-5 sensitive application: synthetic entries carry `SemFlags::SECRET` too.
    sensitive_app: bool,
}

/// One live synthetic container tracked by the writer.
#[derive(Clone, Debug)]
struct SynthEntry {
    id: DocNodeId,
    parent: DocNodeId,
    role: SynthRole,
    name: Arc<str>,
    plugin: Arc<str>,
    owner: Arc<str>,
    tainted: bool,
    members: Vec<DocNodeId>,
}

/// One live synthetic button tracked by the writer.
#[derive(Clone, Debug)]
struct ButtonEntry {
    id: DocNodeId,
    parent: DocNodeId,
    host: DocNodeId,
    action: u16,
    name: Arc<str>,
    plugin: Arc<str>,
    owner: Arc<str>,
    tainted: bool,
}

/// One live synthetic checkable control tracked by the writer (ADR-0029 r2).
#[derive(Clone, Debug)]
struct CheckableEntry {
    id: DocNodeId,
    parent: DocNodeId,
    host: DocNodeId,
    action: u16,
    name: Arc<str>,
    state: Check,
    plugin: Arc<str>,
    owner: Arc<str>,
    tainted: bool,
}

/// One container plan validated against the mirror for this batch.
#[derive(Clone, Debug)]
struct ValPlan {
    plan: SynthPlan,
    lo: usize,
    hi: usize,
    member_ids: Vec<DocNodeId>,
}

/// Build the desired child lists of `parent` and its containers from the source children and
/// the validated container plans. `parent_plan` is the containing plan (`None` at the parent
/// level); `plans` are all containers declared on this observed parent (nested included).
#[allow(clippy::too_many_arguments)]
fn compose_synth_children(
    lo: usize,
    hi: usize,
    parent_plan: Option<usize>,
    plans: &[ValPlan],
    plan_parent: &[Option<usize>],
    children_docs: &[Option<DocNodeId>],
    container_ids: &HashMap<SynthKey, DocNodeId>,
    controls_after: &HashMap<DocNodeId, Vec<DocNodeId>>,
    out: &mut Vec<ChildSpec>,
    container_syncs: &mut Vec<(usize, Vec<ChildSpec>)>,
) {
    let mut pos = lo;
    while pos <= hi {
        let next_plan = plans
            .iter()
            .enumerate()
            .filter(|(i, p)| plan_parent[*i] == parent_plan && p.lo == pos)
            .max_by_key(|(_, p)| p.hi)
            .map(|(i, _)| i);
        if let Some(pi) = next_plan {
            let p = &plans[pi];
            if let Some(&cid) = container_ids.get(&p.plan.key) {
                out.push(ChildSpec::Existing(cid));
                let mut kids: Vec<ChildSpec> = Vec::new();
                let mut nested: Vec<(usize, Vec<ChildSpec>)> = Vec::new();
                compose_synth_children(
                    p.lo,
                    p.hi,
                    Some(pi),
                    plans,
                    plan_parent,
                    children_docs,
                    container_ids,
                    controls_after,
                    &mut kids,
                    &mut nested,
                );
                container_syncs.push((pi, kids));
                container_syncs.extend(nested);
            }
            pos = p.hi + 1;
        } else {
            if let Some(Some(id)) = children_docs.get(pos).copied() {
                out.push(ChildSpec::Existing(id));
                if let Some(controls) = controls_after.get(&id) {
                    for c in controls {
                        out.push(ChildSpec::Existing(*c));
                    }
                }
            }
            pos += 1;
        }
    }
}

/// Fused entry of a synthetic node: an ordinary node of its role with the `SYNTHETIC` flag;
/// a T3-trusted container's name is tainted (ADR-0029 §2.3).
fn synth_sem_entry(
    role: SemRole,
    name: &Arc<str>,
    tainted: bool,
    secret: bool,
    check: Option<Check>,
    sem_rev: u32,
) -> Arc<SemEntry> {
    let has_name = !name.is_empty();
    let mut entry = SemEntry {
        sem: Semantics {
            role,
            flags: SemFlags::SYNTHETIC
                | SemFlags::ROLE_AUTHORED
                | if secret {
                    SemFlags::SECRET
                } else {
                    SemFlags::empty()
                },
            ..Semantics::default()
        },
        name: has_name.then(|| Arc::clone(name)),
        ..SemEntry::default()
    };
    entry.known.set(Group::Role, true);
    entry.known.set(Group::Name, has_name);
    if let Some(c) = check {
        entry.sem.check = c;
        // The composed host-context name is the control's own label (no following visible
        // label text), so browse lines and focus speech always include it.
        entry.sem.name_from = NameFrom::Author;
        entry.known.set(Group::Check, true);
    }
    if tainted {
        entry.prov.set(Group::Role, ProvCode::DerivedTainted);
        entry.prov.set(Group::Name, ProvCode::DerivedTainted);
        if check.is_some() {
            entry.prov.set(Group::Check, ProvCode::DerivedTainted);
            entry.taint.set(Group::Check, TrustTier::T3Untrusted.code());
        }
        entry.taint.set(Group::Role, TrustTier::T3Untrusted.code());
        entry.taint.set(Group::Name, TrustTier::T3Untrusted.code());
    } else {
        entry.prov.set(Group::Role, ProvCode::Derived);
        entry.prov.set(Group::Name, ProvCode::Derived);
        if check.is_some() {
            entry.prov.set(Group::Check, ProvCode::Derived);
        }
    }
    entry.sem_rev = sem_rev.max(1);
    Arc::new(entry)
}

/// Node spec of a synthetic node. `container_role` is `Some` for a container (block roles get
/// `BLOCK`, a region is a `REGION` landmark); `None` for a button.
#[allow(clippy::too_many_arguments)] // one flat builder for containers, buttons and checkables
fn synth_spec(
    info: SynthInfo,
    sem_role: SemRole,
    name: &Arc<str>,
    container_role: Option<SynthRole>,
    tainted: bool,
    secret: bool,
    check: Option<Check>,
    sem_rev: u32,
) -> NodeSpec {
    let mut flags = NodeFlags::NONE;
    if let Some(r) = container_role {
        if matches!(r, SynthRole::Region) {
            flags = flags | NodeFlags::REGION;
        }
        if matches!(
            r,
            SynthRole::Region
                | SynthRole::Banner
                | SynthRole::Complementary
                | SynthRole::ContentInfo
                | SynthRole::Main
                | SynthRole::Navigation
                | SynthRole::Search
                | SynthRole::Form
                | SynthRole::List
        ) {
            flags = flags | NodeFlags::BLOCK;
        }
    }
    let data = Arc::new(NodeData {
        sem: Some(synth_sem_entry(
            sem_role, name, tainted, secret, check, sem_rev,
        )),
        basis: SrcBasis {
            known: false,
            native: sem_role,
            ..SrcBasis::default()
        },
        synth: Some(Arc::new(info)),
        ..NodeData::default()
    });
    let mut spec = NodeSpec::new(sem_role).flags(flags);
    if !name.is_empty() {
        spec.name = Some(Arc::clone(name));
    }
    spec.data = Some(data);
    spec
}

/// One batch, collected.
#[derive(Debug, Default)]
struct Collected {
    reset: Option<SrcNodeId>,
    upserts: Vec<SrcNode>,
    upsert_ix: HashMap<SrcNodeId, usize>,
    lists: HashMap<SrcNodeId, Vec<SrcNodeId>>,
    list_order: Vec<SrcNodeId>,
    removed: Vec<SrcNodeId>,
    texts: Vec<(SrcNodeId, TextEdit)>,
    /// Fused entries of the nodes this batch builds or updates (read once from the stage).
    sems: HashMap<SrcNodeId, Arc<SemEntry>>,
    /// Source nodes whose fused existence patch hides them (node or observed ancestor).
    hidden: HashSet<SrcNodeId>,
}

impl Collected {
    fn sem(&self, id: SrcNodeId) -> Option<Arc<SemEntry>> {
        self.sems.get(&id).cloned()
    }

    fn is_hidden(&self, id: SrcNodeId) -> bool {
        self.hidden.contains(&id)
    }

    fn take_node(&mut self, id: SrcNodeId) -> Option<SrcNode> {
        let ix = self.upsert_ix.get(&id).copied()?;
        // Leave a hole the later passes skip; indexes stay valid.
        Some(std::mem::replace(
            &mut self.upserts[ix],
            placeholder_node(SrcNodeId(u64::MAX)),
        ))
        .filter(|n| n.id == id)
    }
}

fn placeholder_node(id: SrcNodeId) -> SrcNode {
    SrcNode::placeholder(id)
}

/// RL-3 churn watch (ADR-0030): the member ends of a list before a batch.
struct ListSnap {
    id: DocNodeId,
    first: Option<DocNodeId>,
    last: Option<DocNodeId>,
}

fn list_snap(d: &WebDoc, id: DocNodeId) -> Option<ListSnap> {
    let count = d.list_count(id)?;
    Some(ListSnap {
        id,
        first: if count > 0 { d.list_kth(id, 0) } else { None },
        last: if count > 0 {
            d.list_kth(id, count.saturating_sub(1))
        } else {
            None
        },
    })
}

fn nearest_list(d: &WebDoc, id: DocNodeId) -> Option<DocNodeId> {
    let mut cur = Some(id);
    let mut n = 0;
    while let Some(x) = cur {
        if n > 512 {
            break;
        }
        if let Some(v) = d.node(x)
            && v.cats.intersects(gorca_doc::web::Cat::LIST)
            && d.root() != Some(x)
        {
            return Some(x);
        }
        cur = d.parent(x);
        n += 1;
    }
    None
}

fn focus_in_list(d: &WebDoc, list: DocNodeId, focus: DocNodeId) -> bool {
    let mut cur = Some(focus);
    let mut n = 0;
    while let Some(x) = cur {
        if x == list {
            return true;
        }
        if n > 512 {
            break;
        }
        cur = d.parent(x);
        n += 1;
    }
    false
}

fn data_of(n: &SrcNode, sem: Option<Arc<SemEntry>>) -> Arc<NodeData> {
    Arc::new(NodeData {
        src: Some(n.id),
        local: n.local,
        value: None,
        article_tag: n.rec.as_ref().is_some_and(|r| r.tag.as_str() == "article"),
        sem,
        basis: super::flags_sem::basis_of(n),
        observed_name: n.name.clone(),
        policy: None,
        extent: None,
        vacts: None,
        synth: None,
    })
}

/// The name the mirror carries: the fused one (a plugin fact, a user rule or a name from content
/// beat the observed one, ADR-0022), else the observed one. Every presentation path (browse
/// lines, quick navigation, the elements list, focus) reads this single field, so none of them
/// can fall back to an observed-only name. A page can put a megabyte in aria-label: the
/// translator applies the source's cap again.
fn fused_name(observed: Option<&Arc<str>>, sem: Option<&SemEntry>) -> Option<Arc<str>> {
    let name = sem
        .and_then(|e| e.name.as_ref())
        .filter(|n| !n.trim().is_empty())
        .or(observed)?;
    if name.len() > gorca_doc_source_api::limits::MAX_NAME_BYTES {
        let mut t = name.to_string();
        gorca_doc_source_api::limits::clip_text(
            &mut t,
            gorca_doc_source_api::limits::MAX_NAME_BYTES,
        );
        Some(Arc::from(t))
    } else {
        Some(Arc::clone(name))
    }
}

/// A node's mirror spec (without break flags, which depend on the siblings).
pub fn spec_of(
    n: &SrcNode,
    nested_doc: bool,
    sem: Option<Arc<SemEntry>>,
    hidden: bool,
) -> NodeSpec {
    let (flags, level) = super::flags_sem::flags_of(n, sem.as_deref(), nested_doc);
    let flags = if hidden {
        flags | NodeFlags::HIDDEN
    } else {
        flags
    };
    let mut s = NodeSpec::new(n.model_role(sem.as_deref()))
        .level(level)
        .flags(flags);
    s.name = fused_name(n.name.as_ref(), sem.as_deref());
    s.text = clip_arc(n.text.as_ref());
    s.data(data_of(n, sem))
}

/// The secret entry for a node of an X-5 application when fusion produced none (a source
/// without fusion tables): the source's role and states, marked with the shared secret flag.
fn secret_entry_for(n: &SrcNode) -> SemEntry {
    let mut e = SemEntry::default();
    if let Some(r) = &n.rec {
        e.sem = r.sem.clone();
        e.name.clone_from(&r.name);
    } else {
        e.sem.role = n.synth_role;
    }
    e.sem.flags |= SemFlags::SECRET;
    e
}

/// [`spec_of`] with the X-5 sensitive-app mark: every node carries a secret entry in its data
/// even when the source has no fusion tables.
fn spec_of_x5(
    n: &SrcNode,
    nested_doc: bool,
    sem: Option<&Arc<SemEntry>>,
    sensitive_app: bool,
    hidden: bool,
) -> NodeSpec {
    let mut s = spec_of(n, nested_doc, sem.cloned(), hidden);
    if sensitive_app {
        let e = match sem {
            Some(e) => gorca_model::with_secret_entry(e),
            None => secret_entry_for(n),
        };
        if let Some(d) = s.data.take() {
            let mut d = (*d).clone();
            d.sem = Some(Arc::new(e));
            s.data = Some(Arc::new(d));
        }
    }
    s
}

fn without_breaks(f: NodeFlags) -> NodeFlags {
    NodeFlags(f.0 & !(NodeFlags::BREAK_BEFORE.0 | NodeFlags::CELL_SEP.0))
}

/// FT-4 over one sibling list: a line break before a block and before whatever follows one.
/// Hidden siblings are skipped. Returns the new flags.
pub fn assign_breaks(flags: &mut [NodeFlags]) {
    let mut prev_block = false;
    let mut seen = false;
    for f in flags.iter_mut() {
        let hidden = f.contains(NodeFlags::HIDDEN);
        let block = f.contains(NodeFlags::BLOCK);
        let want = !hidden && (block || prev_block);
        let gap = !hidden && !want && seen && f.contains(NodeFlags::CELL);
        *f = if want {
            without_breaks(*f) | NodeFlags::BREAK_BEFORE
        } else if gap {
            without_breaks(*f) | NodeFlags::CELL_SEP
        } else {
            without_breaks(*f)
        };
        if !hidden {
            prev_block = block;
            seen = true;
        }
    }
}

/// Roles that get a U+FFFC object marker when nothing else speaks for them (FT-6).
fn marker_role(r: SemRole) -> bool {
    matches!(
        r,
        SemRole::Img
            | SemRole::Checkbox
            | SemRole::MenuItemCheckbox
            | SemRole::Radio
            | SemRole::MenuItemRadio
            | SemRole::Button
            | SemRole::Switch
            | SemRole::TextBox
            | SemRole::SearchBox
            | SemRole::PasswordBox
            | SemRole::Combobox
            | SemRole::Slider
            | SemRole::SpinButton
            | SemRole::ProgressBar
    )
}

/// A node that has a name but nothing else to show, of any role other than the document itself
/// and the plain text runs: it presents its name as its content, as NVDA's Gecko buffer renders
/// the name of a node with no useful content (and a space so the node can be reached). The
/// anchor is the same U+FFFC marker; the presentation reads the name from the node.
fn name_only_role(r: SemRole, name: Option<&str>) -> bool {
    name.is_some_and(|n| !n.trim().is_empty())
        && !matches!(
            r,
            SemRole::DocumentWeb | SemRole::Document | SemRole::StaticText
        )
}

/// Does `[from, to)` hold anything but white space (a line break counts as white space)?
fn has_visible_text(doc: &WebDoc, from: u32, to: u32) -> bool {
    const STEP: u32 = 128;
    let mut at = from;
    let mut buf = String::new();
    while at < to {
        let end = at.saturating_add(STEP).min(to);
        buf.clear();
        doc.read_text(at, end, &mut buf);
        if buf.chars().any(|c| !c.is_whitespace()) {
            return true;
        }
        at = end;
    }
    false
}

/// NVDA renders no children of a combo box, of an interactive list box or of a tree (only the
/// selected item, which is the container's value): gecko_ia2.cpp `renderChildren = false`. A name
/// below one of them is no content.
/// The nearest ancestor of `id` that is not a synthetic container: the observed parent level
/// the writer composes.
fn observed_parent(doc: &WebDoc, mut id: DocNodeId) -> Option<DocNodeId> {
    let mut hops = 0;
    while let Some(p) = doc.parent(id) {
        let synthetic_container = doc
            .node(p)
            .and_then(|v| v.synth())
            .is_some_and(|s| matches!(s.kind, SynthKind::Container { .. }));
        if !synthetic_container {
            return Some(p);
        }
        id = p;
        hops += 1;
        if hops > 64 {
            break;
        }
    }
    None
}

/// Synthetic containers above `node` in the published tree (SN-6 depth counts total synthetic
/// ancestry, not only containers declared on the same observed parent).
fn synthetic_ancestor_depth(doc: &WebDoc, node: DocNodeId) -> u8 {
    let mut depth = 0u8;
    let mut cur = doc.parent(node);
    let mut hops = 0u32;
    while let Some(p) = cur {
        hops += 1;
        if hops > MAX_DEPTH + 64 {
            break;
        }
        if doc
            .node(p)
            .and_then(|v| v.synth())
            .is_some_and(|s| matches!(s.kind, SynthKind::Container { .. }))
        {
            depth = depth.saturating_add(1);
        }
        cur = doc.parent(p);
    }
    depth
}

/// Depth of `node` in the current mirror tree (observing ancestors first keeps nested synthetic
/// levels inside the depth bound while the pass builds them top-down).
fn tree_depth(doc: &WebDoc, node: DocNodeId) -> u32 {
    let mut depth = 0u32;
    let mut cur = doc.parent(node);
    while let Some(p) = cur {
        depth = depth.saturating_add(1);
        if depth > MAX_DEPTH + 64 {
            break;
        }
        cur = doc.parent(p);
    }
    depth
}

fn inside_unrendered(doc: &WebDoc, id: DocNodeId) -> bool {
    let mut cur = doc.parent(id);
    for _ in 0..8 {
        let Some(p) = cur else { return false };
        if doc
            .node(p)
            .is_some_and(|v| matches!(v.role, SemRole::Combobox | SemRole::Listbox | SemRole::Tree))
        {
            return true;
        }
        cur = doc.parent(p);
    }
    false
}

struct Built {
    spec: SubtreeSpec,
    /// Source ids of the spec's nodes in preorder (zip with `OpOutput::created`).
    order: Vec<SrcNodeId>,
}

impl Translator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark every synthetic node secret (ADR-0002 X-5).
    pub fn set_sensitive_app(&mut self, on: bool) {
        self.sensitive_app = on;
    }

    #[cfg(test)]
    pub fn stats(&self) -> TranslatorStats {
        TranslatorStats {
            text_clipped: TEXT_CLIPPED.load(std::sync::atomic::Ordering::Relaxed),
            ..self.stats
        }
    }

    /// Count `n` cut nodes; the first cut of a document is logged (once, no content).
    fn cut(&mut self, n: u64) {
        if self.stats.truncated == 0 && n > 0 {
            tracing::warn!("document exceeded a mirror cap; excess nodes are cut and counted");
        }
        self.stats.truncated = self.stats.truncated.saturating_add(n);
    }

    /// The mirror id of a source id.
    #[cfg(test)]
    pub fn id_of(&self, src: SrcNodeId) -> Option<DocNodeId> {
        self.by_src.get(&src).copied()
    }

    #[cfg(test)]
    pub fn known(&self) -> usize {
        self.by_src.len()
    }

    /// Rebuild the id map from the mirror (after a rejected batch, or a copy-on-publish clone).
    pub fn resync(&mut self, doc: &WebDoc) {
        self.by_src.clear();
        self.anchored.clear();
        self.synth.clear();
        self.synth_by_parent.clear();
        self.buttons.clear();
        self.buttons_by_host.clear();
        self.checkables.clear();
        self.checkables_by_host.clear();
        for id in doc.preorder() {
            let Some(v) = doc.node(id) else { continue };
            if let Some(src) = v.data.and_then(|m| m.src) {
                self.by_src.insert(src, id);
            }
            if v.text == Some("\u{FFFC}") && !marker_role(v.role) && name_only_role(v.role, v.name)
            {
                self.anchored.insert(id);
            }
            let Some(info) = v.synth() else { continue };
            let parent = observed_parent(doc, id).unwrap_or(id);
            match &info.kind {
                SynthKind::Container { role } => {
                    let members: Vec<DocNodeId> = doc.children(id).collect();
                    self.synth.insert(
                        info.key,
                        SynthEntry {
                            id,
                            parent,
                            role: *role,
                            name: Arc::from(v.name.unwrap_or("")),
                            plugin: Arc::clone(&info.plugin),
                            owner: Arc::clone(&info.owner),
                            tainted: info.tainted,
                            members,
                        },
                    );
                    let list = self.synth_by_parent.entry(parent).or_default();
                    if !list.contains(&info.key) {
                        list.push(info.key);
                    }
                }
                SynthKind::Button { host, action } => {
                    self.buttons.insert(
                        info.key,
                        ButtonEntry {
                            id,
                            parent,
                            host: *host,
                            action: *action,
                            name: Arc::from(v.name.unwrap_or("")),
                            plugin: Arc::clone(&info.plugin),
                            owner: Arc::clone(&info.owner),
                            tainted: info.tainted,
                        },
                    );
                    let list = self.buttons_by_host.entry(*host).or_default();
                    if !list.contains(&info.key) {
                        list.push(info.key);
                    }
                }
                SynthKind::Checkable { host, action } => {
                    let state = v
                        .sem_ref()
                        .and_then(checkable_state)
                        .unwrap_or(Check::NotCheckable);
                    self.checkables.insert(
                        info.key,
                        CheckableEntry {
                            id,
                            parent,
                            host: *host,
                            action: *action,
                            name: Arc::from(v.name.unwrap_or("")),
                            state,
                            plugin: Arc::clone(&info.plugin),
                            owner: Arc::clone(&info.owner),
                            tainted: info.tainted,
                        },
                    );
                    let list = self.checkables_by_host.entry(*host).or_default();
                    if !list.contains(&info.key) {
                        list.push(info.key);
                    }
                }
            }
        }
    }

    fn collect(batch: Vec<DocDelta>) -> Collected {
        let mut c = Collected::default();
        for d in batch {
            match d {
                DocDelta::Reset { root, .. } => c.reset = Some(root),
                DocDelta::Upsert(nodes) => {
                    for n in nodes {
                        // Last wins within a batch.
                        if let Some(ix) = c.upsert_ix.get(&n.id).copied() {
                            c.upserts[ix] = n;
                        } else {
                            c.upsert_ix.insert(n.id, c.upserts.len());
                            c.upserts.push(n);
                        }
                    }
                }
                DocDelta::Children { parent, children } => {
                    if c.lists.insert(parent, children.to_vec()).is_none() {
                        c.list_order.push(parent);
                    }
                }
                DocDelta::Text { node, edit } => c.texts.push((node, edit)),
                DocDelta::Removed(ids) => c.removed.extend(ids),
                DocDelta::Hint(_) | DocDelta::Settled { .. } => {}
            }
        }
        c
    }

    /// Apply one settled batch. On `Err` the maps were rebuilt from the mirror and the caller
    /// should ask the source for a rebuild.
    #[cfg(test)]
    pub fn apply(
        &mut self,
        w: &mut DocWriter,
        batch: Vec<DocDelta>,
    ) -> Result<BatchOutcome, DocError> {
        // The nodes get the entries a source would have given them (see `legacy_sem`).
        let sem = super::legacy_sem_tests::LegacySem::of(&batch);
        self.apply_fused(w, batch, &sem, &[])
    }

    /// [`Translator::apply`] with the fusion stage's answers: every node the batch builds or
    /// updates carries its fused entry in its meta (the entry is part of the back copy before
    /// the publish), and `changed` lists nodes whose entry changed without an upsert (a
    /// neighbour's content, a fact): their meta is patched in place.
    /// The step the last batch was in (the log line of a rejected batch names it).
    pub fn stage(&self) -> &'static str {
        self.stage
    }

    /// Note for the next batch whether a scroll or a focus move happened within the RL-3 window
    /// (ADR-0030). The actor sets this before every flush; it is consumed by the next batch.
    pub fn set_churn_gate(&mut self, scroll_recent: bool, focus: Option<DocNodeId>) {
        self.gate_scroll = scroll_recent;
        self.gate_focus = focus;
    }

    /// Mark every node already in the document mirror secret (X-5 live denylist reload). Source
    /// nodes get the shared SECRET flag on their fused entry (or the entry the stage supplies
    /// next); synthetic nodes keep their identity and gain the flag.
    pub fn mark_all_secret(&mut self, w: &mut DocWriter) {
        self.sensitive_app = true;
        let updates: Vec<(DocNodeId, Arc<NodeData>)> = {
            let doc = w.doc();
            doc.preorder()
                .filter_map(|id| {
                    let v = doc.node(id)?;
                    if crate::speakable::node_is_secret(&v) {
                        return None;
                    }
                    let sem: Arc<SemEntry> = if let Some(e) = v.sem() {
                        Arc::new(gorca_model::with_secret_entry(e.as_ref()))
                    } else {
                        let name: Arc<str> = Arc::from(v.name.unwrap_or(""));
                        synth_sem_entry(v.role, &name, false, true, None, 1)
                    };
                    let mut data = v.data.cloned().unwrap_or_default();
                    data.sem = Some(sem);
                    Some((id, Arc::new(data)))
                })
                .collect()
        };
        for (id, data) in updates {
            let patch = PropsPatch {
                data: Some(Some(data)),
                ..PropsPatch::default()
            };
            if w.apply(DocOp::SetProps { id, patch }).is_err() {
                tracing::debug!(doc_node = ?id, "secret re-mark skipped a gone node");
            }
        }
    }

    pub fn apply_fused(
        &mut self,
        w: &mut DocWriter,
        batch: Vec<DocDelta>,
        sem: &dyn SemLookup,
        changed: &[SrcNodeId],
    ) -> Result<BatchOutcome, DocError> {
        self.stats.batches += 1;
        self.pending_anchors.clear();
        let (scroll, focus) = (self.gate_scroll, self.gate_focus);
        self.gate_scroll = false;
        self.gate_focus = None;
        let r = self.apply_inner(w, batch, sem, changed, scroll, focus);
        if r.is_err() {
            self.stats.rejected += 1;
            let snapshot = w.doc().clone();
            self.resync(&snapshot);
            self.orphans.clear();
            self.deferred.clear();
        }
        r
    }

    fn apply_inner(
        &mut self,
        w: &mut DocWriter,
        batch: Vec<DocDelta>,
        sem: &dyn SemLookup,
        changed: &[SrcNodeId],
        gate_scroll: bool,
        gate_focus: Option<DocNodeId>,
    ) -> Result<BatchOutcome, DocError> {
        let mut c = Self::collect(batch);
        let mut out = BatchOutcome::default();
        let mut touched: HashSet<DocNodeId> = HashSet::new();
        let mut break_parents: HashSet<DocNodeId> = HashSet::new();

        // Orphans and deferred lists from earlier batches join this one.
        for (id, n) in self.orphans.drain() {
            if !c.upsert_ix.contains_key(&id) {
                c.upsert_ix.insert(id, c.upserts.len());
                c.upserts.push(n);
            }
        }
        for (p, list) in self.deferred.drain() {
            if !c.lists.contains_key(&p) {
                c.list_order.push(p);
                c.lists.insert(p, list);
            }
        }

        // Input policies (ADR-0032) are read for the same nodes after the mirror holds them; the
        // pass costs nothing while no policy exists in the stage or the mirror.
        let policy_pass = sem.has_policies() || w.doc().policy_nodes() > 0;
        let extent_pass = sem.has_extents() || w.doc().extent_nodes() > 0;
        let vact_pass = sem.has_vacts() || w.doc().vacts_nodes() > 0;
        let structure_pass = sem.has_structure()
            || vact_pass
            || w.doc().synth_nodes() > 0
            || !self.synth.is_empty()
            || !self.buttons.is_empty()
            || !self.checkables.is_empty();
        let mut policy_cands: Vec<SrcNodeId> = Vec::new();
        if policy_pass {
            policy_cands.extend(c.upserts.iter().map(|n| n.id));
            policy_cands.extend(c.lists.values().flatten().copied());
            policy_cands.extend(changed.iter().copied());
        }
        let mut extent_cands: Vec<SrcNodeId> = Vec::new();
        if extent_pass {
            extent_cands.extend(c.upserts.iter().map(|n| n.id));
            extent_cands.extend(c.lists.values().flatten().copied());
            extent_cands.extend(changed.iter().copied());
        }
        let mut vact_cands: Vec<SrcNodeId> = Vec::new();
        let mut vact_list_parents: Vec<SrcNodeId> = Vec::new();
        if vact_pass {
            vact_cands.extend(c.upserts.iter().map(|n| n.id));
            vact_cands.extend(c.lists.values().flatten().copied());
            vact_cands.extend(changed.iter().copied());
            vact_list_parents.extend(c.lists.keys().copied());
        }
        // The fused entries of every node that may be built or updated now: upserted nodes,
        // parked orphans (already in `upserts`) and the nodes of the child lists.
        if !c.upserts.is_empty() || !c.lists.is_empty() {
            let ids = c
                .upserts
                .iter()
                .map(|n| n.id)
                .chain(c.lists.values().flatten().copied());
            let mut sems = HashMap::new();
            let mut hidden = HashSet::new();
            for id in ids {
                if let Some(e) = sem.sem(id) {
                    sems.insert(id, e);
                }
                if sem.hidden(id) {
                    hidden.insert(id);
                }
            }
            c.sems = sems;
            c.hidden = hidden;
        }

        // RL-3 churn watch (ADR-0030): snapshot the member ends of every list this batch may
        // change, before any mutation. A later change of the first or last member is an
        // end-of-list churn episode.
        let mut churn_watch: Vec<ListSnap> = Vec::new();
        if c.reset.is_none() && !self.by_src.is_empty() {
            let mut cands: Vec<DocNodeId> = Vec::new();
            for p in c.lists.keys().chain(c.removed.iter()) {
                if let Some(id) = self.by_src.get(p).copied()
                    && let Some(l) = nearest_list(w.doc(), id)
                {
                    cands.push(l);
                }
            }
            for n in &c.upserts {
                if let Some(id) = self.by_src.get(&n.id).copied()
                    && let Some(l) = nearest_list(w.doc(), id)
                {
                    cands.push(l);
                }
            }
            cands.sort_unstable_by_key(|id| (id.slot(), id.generation()));
            cands.dedup();
            for l in cands {
                if let Some(s) = list_snap(w.doc(), l) {
                    churn_watch.push(s);
                }
            }
        }

        // 1. A new document: the root stays, the rest of the tree goes.
        self.stage = "reset";
        if let Some(root_src) = c.reset {
            out.reset = true;
            let root_hidden = sem.hidden(root_src);
            self.begin_document(w, root_src, root_hidden, &mut c, &mut out, &mut touched)?;
        }

        self.stage = "child lists";
        // Remember the observed child lists: the synthetic structure pass re-resolves containers
        // from them without reading the mirror's inserted levels.
        for (p, list) in &c.lists {
            self.src_children.insert(*p, list.clone());
        }
        // 2. Child lists, parents first: a list whose parent is mirrored is applied now; the
        // lists of nodes created on the way are consumed while their subtree is assembled.
        let order = c.list_order.clone();
        for p_src in order {
            let Some(p) = self.by_src.get(&p_src).copied() else {
                continue;
            };
            let Some(list) = c.lists.remove(&p_src) else {
                continue;
            };
            self.sync_children(w, p, &list, &mut c, &mut out, &mut touched)?;
            break_parents.insert(p);
        }
        // Lists whose parent is still unknown wait for it.
        if !c.lists.is_empty() {
            let held: usize =
                self.deferred.values().map(Vec::len).sum::<usize>() + self.orphans.len();
            let mut room = MAX_PENDING.saturating_sub(held);
            for (p, mut list) in c.lists.drain() {
                list.truncate(MAX_CHILDREN);
                if list.len() <= room {
                    room -= list.len();
                    self.deferred.insert(p, list);
                } else {
                    self.stats.orphans_dropped += 1;
                }
            }
        }

        // 3. Removals nothing kept.
        self.stage = "removals";
        // A removed node can have been a virtual-action target of an ancestor (SubMatch): its
        // host must re-resolve after the removal, so remember its ancestors while still attached.
        let mut removed_vact_ancestors: Vec<SrcNodeId> = Vec::new();
        if vact_pass {
            let doc = w.doc();
            for src in &c.removed {
                if let Some(id) = self.by_src.get(src).copied() {
                    removed_vact_ancestors.extend(ancestor_srcs(doc, id));
                }
            }
        }
        for src in std::mem::take(&mut c.removed) {
            let Some(id) = self.by_src.get(&src).copied() else {
                self.orphans.remove(&src);
                continue;
            };
            let doc = w.doc();
            if !doc.is_attached(id) || doc.root() == Some(id) {
                continue;
            }
            if let Some(p) = doc.parent(id) {
                break_parents.insert(p);
            }
            w.apply(DocOp::RemoveSubtree { id })?;
            out.removed += 1;
        }

        // 4. Props and text of nodes that already existed.
        self.stage = "props and text";
        let upserts = std::mem::take(&mut c.upserts);
        // One budget for both pending pools (N4): parked ids plus parked orphans.
        let mut held: usize =
            self.deferred.values().map(Vec::len).sum::<usize>() + self.orphans.len();
        for n in upserts {
            if n.id.0 == u64::MAX {
                continue; // consumed by a subtree build
            }
            match self.by_src.get(&n.id).copied() {
                Some(id) => {
                    let e = c.sems.get(&n.id);
                    let hidden = c.is_hidden(n.id);
                    Self::update_known(
                        w,
                        id,
                        &n,
                        e,
                        hidden,
                        self.sensitive_app,
                        &mut out,
                        &mut touched,
                        &mut break_parents,
                    )?;
                }
                None => {
                    if held < MAX_PENDING {
                        self.orphans.insert(n.id, n);
                        held += 1;
                    } else {
                        self.stats.orphans_dropped += 1;
                    }
                }
            }
        }
        for (src, edit) in std::mem::take(&mut c.texts) {
            if let Some(id) = self.by_src.get(&src).copied() {
                Self::apply_text_edit(w, id, &edit, &mut touched)?;
            } else if let Some(n) = self.orphans.get_mut(&src)
                && let TextEdit::Replace(t) = edit
            {
                n.text = Some(t);
            }
        }

        self.stage = "patched entries";
        // 4b. Entries that changed without an upsert (a neighbour's content, a forwarded fact):
        // the meta is patched in place. Not a content change: nothing is marked touched.
        for src in changed {
            if c.upsert_ix.contains_key(src) {
                continue;
            }
            if let Some(id) = self.by_src.get(src).copied()
                && w.doc().is_attached(id)
                && let Some(e) = sem.sem(*src)
            {
                Self::patch_sem(w, id, e, sem.hidden(*src), &mut break_parents, &mut touched)?;
            }
        }

        // 4c. Input policies: the node's data carries what the stage resolved (ADR-0032). Not a
        // content change: nothing is marked touched.
        if policy_pass {
            self.stage = "input policies";
            policy_cands.sort_unstable_by_key(|s| s.0);
            policy_cands.dedup();
            for src in policy_cands {
                if let Some(id) = self.by_src.get(&src).copied()
                    && w.doc().is_attached(id)
                {
                    out.policy_changed |= Self::patch_policy(w, id, sem.policy(src))?;
                }
            }
        }

        // 4d. List extent claims (ADR-0030 RL-2): what the plugin bridge resolved for the node.
        // Not a content change: nothing is marked touched. The node keeps its churn suspicion.
        if extent_pass {
            self.stage = "list extents";
            extent_cands.sort_unstable_by_key(|s| s.0);
            extent_cands.dedup();
            for src in extent_cands {
                if let Some(id) = self.by_src.get(&src).copied()
                    && w.doc().is_attached(id)
                {
                    Self::patch_extent(w, id, sem.extent(src))?;
                }
            }
        }

        // 4d2. Virtual actions (ADR-0028): the stage's resolved side table, with sub targets
        // mapped from source ids to the mirror's neutral node keys and re-checked for the
        // host's observed subtree (depth <= 8) and secrets.
        let mut button_hosts: HashSet<DocNodeId> = HashSet::new();
        if vact_pass {
            self.stage = "virtual actions";
            // Sub targets resolve against the host's observed subtree, so a host's actions
            // change when a descendant is added, removed or replaced. Re-resolve the ancestors
            // (up to the ADR-0028 subtree depth) of every node this batch touched, not only the
            // nodes whose own fact changed.
            let mut extra = removed_vact_ancestors;
            extra.extend(vact_list_parents);
            {
                let doc = w.doc();
                for id in vact_cands
                    .iter()
                    .filter_map(|s| self.by_src.get(s))
                    .copied()
                {
                    extra.extend(ancestor_srcs(doc, id));
                }
            }
            // Only a stage with virtual actions can re-resolve a host from an ancestor; without
            // one (the plain translator or a document without any vact source) an ancestor's
            // table is left alone, so a manual/legacy side table is not wiped by a child edit.
            let has_vacts_sem = sem.has_vacts();
            vact_cands.extend(
                extra
                    .into_iter()
                    .filter(|a| has_vacts_sem || sem.vacts(*a).is_some()),
            );
            vact_cands.sort_unstable_by_key(|s| s.0);
            vact_cands.dedup();
            for src in vact_cands {
                if let Some(id) = self.by_src.get(&src).copied()
                    && w.doc().is_attached(id)
                {
                    button_hosts.insert(id);
                    let want = sem
                        .vacts(src)
                        .map(|v| Self::resolve_vacts(w.doc(), id, &v, &self.by_src));
                    let want = want.filter(|v| !v.is_empty()).map(Arc::new);
                    Self::patch_vacts(w, id, want)?;
                }
            }
        }

        // 4d3. Synthetic nodes (ADR-0029): containers declared by the plugin bridge and buttons
        // from first-party `show = button` offers. Built through the same DocOps and the same
        // category feed as every node (SN-5); no consumer special-cases them.
        if structure_pass {
            self.stage = "synthetic nodes";
            self.structure_pass(
                w,
                sem,
                &button_hosts,
                &mut out,
                &mut touched,
                &mut break_parents,
            )?;
        }

        // 4e. RL-3 suspicion: an end-of-list membership change in a batch attributed to a
        // recent scroll or a focus move inside the list marks the list suspect (OpenEnded).
        if !churn_watch.is_empty() && (gate_scroll || gate_focus.is_some()) {
            self.stage = "list churn";
            for old in churn_watch {
                if !w.doc().is_attached(old.id) {
                    continue;
                }
                let Some(new) = list_snap(w.doc(), old.id) else {
                    continue;
                };
                let moved_end = old.first != new.first || old.last != new.last;
                if !moved_end {
                    continue;
                }
                let attributed =
                    gate_scroll || gate_focus.is_some_and(|f| focus_in_list(w.doc(), old.id, f));
                if attributed {
                    Self::mark_suspect(w, old.id)?;
                }
            }
        }

        // 5. Breaks, then markers.
        self.stage = "breaks and markers";
        for p in break_parents {
            if w.doc().is_attached(p) {
                Self::recompute_breaks(w, p)?;
            }
        }
        self.markers(w, &touched)?;

        out.touched = touched.iter().copied().take(TOUCHED_CAP).collect();
        // 6. Reap what is still detached.
        self.stage = "reap";
        self.reap(w, &mut out)?;
        Ok(out)
    }

    /// Depth of `id` (root = 0), walking the parent links with a step budget so a corrupt chain
    /// cannot loop; saturates just above [`MAX_DEPTH`].
    fn depth_of(doc: &WebDoc, id: DocNodeId) -> u32 {
        let mut d = 0;
        let mut cur = doc.parent(id);
        while let Some(p) = cur {
            d += 1;
            if d > MAX_DEPTH {
                break;
            }
            cur = doc.parent(p);
        }
        d
    }

    fn nested_doc(doc: &WebDoc, parent: DocNodeId) -> bool {
        let mut cur = Some(parent);
        let mut hops = 0;
        while let Some(p) = cur {
            if doc.node(p).is_some_and(|v| v.role == SemRole::DocumentWeb) {
                return true;
            }
            cur = doc.parent(p);
            hops += 1;
            if hops > 512 {
                break;
            }
        }
        false
    }

    fn begin_document(
        &mut self,
        w: &mut DocWriter,
        root_src: SrcNodeId,
        root_hidden: bool,
        c: &mut Collected,
        out: &mut BatchOutcome,
        touched: &mut HashSet<DocNodeId>,
    ) -> Result<(), DocError> {
        if root_hidden {
            c.hidden.insert(root_src);
        }
        // A new document: no observed lists or synthetic nodes of the old one carry over.
        self.src_children.clear();
        self.synth.clear();
        self.synth_by_parent.clear();
        self.buttons.clear();
        self.buttons_by_host.clear();
        self.checkables.clear();
        self.checkables_by_host.clear();
        let root_node = c
            .take_node(root_src)
            .or_else(|| self.orphans.remove(&root_src))
            .unwrap_or_else(|| placeholder_node(root_src));
        let existing = w.doc().root();
        match existing {
            None => {
                // First document: build the root with whatever children list came with it.
                let built = self.build_spec(&root_node, false, c, true, 0, (0, false));
                let o = w.apply(DocOp::InsertSubtree {
                    parent: None,
                    before: None,
                    subtree: Arc::new(built.spec),
                })?;
                self.register_created(w.doc(), &built.order, &o.created, out, touched);
            }
            Some(root_id) => {
                // Navigation: forget every old source id, keep the arena and the root node.
                let old_locals: Vec<LocalId> = {
                    let doc = w.doc();
                    doc.preorder()
                        .filter(|i| *i != root_id)
                        .filter_map(|i| doc.node(i).and_then(|v| v.data).and_then(|m| m.local))
                        .collect()
                };
                out.join_del.extend(old_locals);
                if let Some(old_local) = w
                    .doc()
                    .node(root_id)
                    .and_then(|v| v.data)
                    .and_then(|m| m.local)
                {
                    out.join_del.push(old_local);
                }
                self.by_src.clear();
                self.orphans.clear();
                self.deferred.clear();
                self.by_src.insert(root_src, root_id);
                let spec = spec_of_x5(
                    &root_node,
                    false,
                    c.sem(root_src).as_ref(),
                    self.sensitive_app,
                    root_hidden,
                );
                let patch = PropsPatch {
                    role: Some(spec.role),
                    level: Some(spec.level),
                    flags: Some(without_breaks(spec.flags)),
                    name: Some(spec.name.clone()),
                    data: Some(spec.data.clone()),
                    ..PropsPatch::default()
                };
                w.apply(DocOp::SetProps { id: root_id, patch })?;
                w.apply(DocOp::SetText {
                    id: root_id,
                    text: spec.text,
                })?;
                if let Some(l) = root_node.local {
                    out.join_add.push((l, root_id));
                }
                // The first list of the new root detaches the old children.
                if let std::collections::hash_map::Entry::Vacant(e) = c.lists.entry(root_src) {
                    e.insert(Vec::new());
                    c.list_order.push(root_src);
                }
                touched.insert(root_id);
            }
        }
        Ok(())
    }

    /// Assemble a spec for `node` and the new children its lists name, iteratively: the source
    /// is untrusted, so a page 100k levels deep or a list cycle must cost time, not the stack
    /// (SL-3). `depth` is the node's depth in the document; anything deeper than [`MAX_DEPTH`]
    /// is cut and counted. Each list is consumed when read, so a cycle ends by itself.
    fn build_spec(
        &mut self,
        node: &SrcNode,
        nested: bool,
        c: &mut Collected,
        is_root: bool,
        depth: u32,
        (already, unrendered): (usize, bool),
    ) -> Built {
        struct Frame {
            spec: NodeSpec,
            kids: std::vec::IntoIter<SrcNodeId>,
            children: Vec<SubtreeSpec>,
            nested: bool,
            depth: u32,
            /// Below a node whose children NVDA does not render (combo box, list box, tree).
            unrendered: bool,
        }
        fn open(
            this: &mut Translator,
            c: &mut Collected,
            order: &mut Vec<SrcNodeId>,
            n: &SrcNode,
            (nested, depth, root, unrendered): (bool, u32, bool, bool),
        ) -> Frame {
            let mut spec = spec_of_x5(
                n,
                nested,
                c.sem(n.id).as_ref(),
                this.sensitive_app,
                c.is_hidden(n.id),
            );
            if root {
                spec.flags = without_breaks(spec.flags);
            }
            order.push(n.id);
            let from_lists = c.lists.remove(&n.id);
            let mut kids = from_lists
                .clone()
                .or_else(|| this.deferred.remove(&n.id))
                .unwrap_or_default();
            if kids.len() > MAX_CHILDREN {
                this.cut((kids.len() - MAX_CHILDREN) as u64);
                kids.truncate(MAX_CHILDREN);
            }
            // A Reset batch builds its lists here; the synthetic structure pass re-resolves
            // containers from them just like lists applied in a later batch.
            if from_lists.is_some() {
                this.src_children.insert(n.id, kids.clone());
            }
            let spec_role = spec.role;
            // A named node with nothing in it gets its anchor with the node (one insert, no
            // second pass over it): the name is its content.
            if kids.is_empty()
                && spec.text.is_none()
                && !unrendered
                && !spec.flags.contains(NodeFlags::HIDDEN)
                && !marker_role(spec_role)
                && name_only_role(spec_role, spec.name.as_deref())
            {
                spec.text = Some(Arc::from("\u{FFFC}"));
                this.pending_anchors.push(n.id);
            }
            Frame {
                spec,
                kids: kids.into_iter(),
                children: Vec::new(),
                nested: nested || spec_role == SemRole::DocumentWeb,
                depth,
                unrendered: unrendered
                    || matches!(
                        spec_role,
                        SemRole::Combobox | SemRole::Listbox | SemRole::Tree
                    ),
            }
        }
        let mut order: Vec<SrcNodeId> = Vec::new();
        let mut stack = vec![open(
            self,
            c,
            &mut order,
            node,
            (nested, depth, is_root, unrendered),
        )];
        loop {
            let Some(top) = stack.last_mut() else {
                // Unreachable: the root frame is only popped below, which returns.
                return Built {
                    spec: SubtreeSpec::leaf(NodeSpec::new(SemRole::Unknown)),
                    order,
                };
            };
            if let Some(k) = top.kids.next() {
                if top.depth + 1 > MAX_DEPTH
                    || self.by_src.len() + already + order.len() >= MAX_DOC_NODES
                {
                    self.cut(1);
                    c.take_node(k);
                    self.orphans.remove(&k);
                    continue;
                }
                let (child_nested, child_depth, child_unrendered) =
                    (top.nested, top.depth + 1, top.unrendered);
                let data = c
                    .take_node(k)
                    .or_else(|| self.orphans.remove(&k))
                    .unwrap_or_else(|| {
                        self.stats.placeholders += 1;
                        placeholder_node(k)
                    });
                let f = open(
                    self,
                    c,
                    &mut order,
                    &data,
                    (child_nested, child_depth, false, child_unrendered),
                );
                stack.push(f);
                continue;
            }
            let Some(mut done) = stack.pop() else {
                continue;
            };
            let mut flags: Vec<NodeFlags> = done.children.iter().map(|s| s.node.flags).collect();
            assign_breaks(&mut flags);
            for (s, f) in done.children.iter_mut().zip(flags) {
                s.node.flags = f;
            }
            let spec = SubtreeSpec::with_children(done.spec, done.children);
            match stack.last_mut() {
                Some(parent) => parent.children.push(spec),
                None => return Built { spec, order },
            }
        }
    }

    /// Record the ids the mirror assigned to newly built nodes.
    fn register_created(
        &mut self,
        doc: &WebDoc,
        order: &[SrcNodeId],
        created: &[DocNodeId],
        out: &mut BatchOutcome,
        touched: &mut HashSet<DocNodeId>,
    ) {
        for (src, id) in order.iter().zip(created) {
            self.by_src.insert(*src, *id);
            touched.insert(*id);
            if let Some(l) = doc.node(*id).and_then(|v| v.data).and_then(|m| m.local) {
                out.join_add.push((l, *id));
            }
        }
        out.created += created.len();
        let by_src = &self.by_src;
        let anchored = &mut self.anchored;
        self.pending_anchors.retain(|src| match by_src.get(src) {
            Some(id) => {
                anchored.insert(*id);
                false
            }
            None => true,
        });
    }

    fn sync_children(
        &mut self,
        w: &mut DocWriter,
        parent: DocNodeId,
        list: &[SrcNodeId],
        c: &mut Collected,
        out: &mut BatchOutcome,
        touched: &mut HashSet<DocNodeId>,
    ) -> Result<(), DocError> {
        let nested = Self::nested_doc(w.doc(), parent);
        let child_depth = Self::depth_of(w.doc(), parent) + 1;
        let parent_unrendered = w.doc().node(parent).is_some_and(|v| {
            matches!(v.role, SemRole::Combobox | SemRole::Listbox | SemRole::Tree)
        }) || inside_unrendered(w.doc(), parent);
        let mut desired: Vec<ChildSpec> = Vec::with_capacity(list.len());
        let mut new_orders: Vec<Vec<SrcNodeId>> = Vec::new();
        let mut seen: HashSet<SrcNodeId> = HashSet::with_capacity(list.len().min(MAX_CHILDREN));
        let mut moved: Vec<DocNodeId> = Vec::new();
        if list.len() > MAX_CHILDREN {
            self.cut((list.len() - MAX_CHILDREN) as u64);
        }
        for k in list.iter().take(MAX_CHILDREN) {
            if !seen.insert(*k) {
                return Err(DocError::Duplicate(
                    self.by_src.get(k).copied().unwrap_or(parent),
                ));
            }
            match self.by_src.get(k).copied() {
                // Reuse a node that is attached or a detached root (op_sync re-attaches the
                // latter, e.g. a child moved between parents in this batch). A node inside a
                // detached subtree cannot be an Existing child: the writer rejects it, so
                // rebuild it instead.
                Some(id)
                    if w.doc().is_attached(id)
                        || (w.doc().contains(id) && w.doc().parent(id).is_none()) =>
                {
                    if w.doc().parent(id) != Some(parent) {
                        moved.push(id);
                    }
                    desired.push(ChildSpec::Existing(id));
                }
                Some(_) | None => {
                    let built_now: usize = new_orders.iter().map(Vec::len).sum();
                    if child_depth > MAX_DEPTH || self.by_src.len() + built_now >= MAX_DOC_NODES {
                        self.cut(1);
                        continue;
                    }
                    let data = c
                        .take_node(*k)
                        .or_else(|| self.orphans.remove(k))
                        .unwrap_or_else(|| {
                            self.stats.placeholders += 1;
                            placeholder_node(*k)
                        });
                    let built = self.build_spec(
                        &data,
                        nested,
                        c,
                        false,
                        child_depth,
                        (built_now, parent_unrendered),
                    );
                    new_orders.push(built.order);
                    desired.push(ChildSpec::New(Arc::new(built.spec)));
                }
            }
        }
        let o = w.apply(DocOp::SyncChildren { parent, desired })?;
        // `created` is the preorder of every new subtree, in desired order.
        let mut at = 0;
        for order in &new_orders {
            let end = (at + order.len()).min(o.created.len());
            self.register_created(w.doc(), order, &o.created[at..end], out, touched);
            at = end;
        }
        touched.insert(parent);
        self.enforce_depth_of_moved(w, &moved, child_depth)?;
        Ok(())
    }

    /// M1: a moved subtree keeps its height, so it can land deeper than [`MAX_DEPTH`]. Walk each
    /// moved subtree (iteratively) from its new depth and remove what is too deep.
    fn enforce_depth_of_moved(
        &mut self,
        w: &mut DocWriter,
        moved: &[DocNodeId],
        child_depth: u32,
    ) -> Result<(), DocError> {
        let mut too_deep: Vec<DocNodeId> = Vec::new();
        for &top in moved {
            let doc = w.doc();
            let mut stack: Vec<(DocNodeId, u32)> = vec![(top, child_depth)];
            let mut steps = 0usize;
            while let Some((n, d)) = stack.pop() {
                steps += 1;
                if steps > MAX_DOC_NODES {
                    break;
                }
                if d > MAX_DEPTH {
                    too_deep.push(n);
                    continue;
                }
                for k in doc.children(n) {
                    stack.push((k, d + 1));
                }
            }
        }
        for id in too_deep {
            if w.doc().contains(id) && w.doc().root() != Some(id) {
                w.apply(DocOp::RemoveSubtree { id })?;
                self.cut(1);
            }
        }
        Ok(())
    }

    fn create_container(
        &mut self,
        w: &mut DocWriter,
        parent: DocNodeId,
        plan: &SynthPlan,
        out: &mut BatchOutcome,
        touched: &mut HashSet<DocNodeId>,
    ) -> Result<Option<DocNodeId>, DocError> {
        let info = SynthInfo {
            key: plan.key,
            kind: SynthKind::Container { role: plan.role },
            plugin: Arc::clone(&plan.plugin),
            owner: Arc::clone(&plan.owner),
            tainted: plan.tainted,
        };
        let secret = self.sensitive_app || crate::speakable::secret(w.doc(), parent);
        let spec = synth_spec(
            info,
            plan.role.sem_role(),
            &plan.name,
            Some(plan.role),
            plan.tainted,
            secret,
            None,
            1,
        );
        let o = w.apply(DocOp::InsertSubtree {
            parent: Some(parent),
            before: None,
            subtree: Arc::new(SubtreeSpec::leaf(spec)),
        })?;
        let Some(&id) = o.created.first() else {
            return Ok(None);
        };
        out.created += 1;
        touched.insert(id);
        self.synth.insert(
            plan.key,
            SynthEntry {
                id,
                parent,
                role: plan.role,
                name: Arc::clone(&plan.name),
                plugin: Arc::clone(&plan.plugin),
                owner: Arc::clone(&plan.owner),
                tainted: plan.tainted,
                members: Vec::new(),
            },
        );
        let list = self.synth_by_parent.entry(parent).or_default();
        if !list.contains(&plan.key) {
            list.push(plan.key);
        }
        Ok(Some(id))
    }

    fn update_container(&mut self, w: &mut DocWriter, plan: &SynthPlan) -> Result<(), DocError> {
        let Some(entry) = self.synth.get(&plan.key).cloned() else {
            return Ok(());
        };
        let info = SynthInfo {
            key: plan.key,
            kind: SynthKind::Container { role: plan.role },
            plugin: Arc::clone(&plan.plugin),
            owner: Arc::clone(&plan.owner),
            tainted: plan.tainted,
        };
        let secret = self.sensitive_app
            || crate::speakable::secret(w.doc(), entry.parent)
            || crate::speakable::secret(w.doc(), entry.id);
        let spec = synth_spec(
            info.clone(),
            plan.role.sem_role(),
            &plan.name,
            Some(plan.role),
            plan.tainted,
            secret,
            None,
            1,
        );
        let (changed, want_flags) = {
            let Some(cur) = w.doc().node(entry.id) else {
                return Ok(());
            };
            let keep = cur.flags.0 & (NodeFlags::BREAK_BEFORE.0 | NodeFlags::CELL_SEP.0);
            let want_flags = NodeFlags(spec.flags.0 | keep);
            let sem_same = cur.data.is_some_and(|d| {
                d.sem.as_deref().is_some_and(|s| {
                    s.sem.role == spec.role && s.name.as_deref().unwrap_or("") == plan.name.as_ref()
                })
            });
            let changed = cur.role != spec.role
                || cur.flags != want_flags
                || cur.name != spec.name.as_deref()
                || cur.synth() != Some(&info)
                || !sem_same;
            (changed, want_flags)
        };
        if changed {
            let patch = PropsPatch {
                role: Some(spec.role),
                level: Some(spec.level),
                flags: Some(want_flags),
                name: Some(spec.name.clone()),
                data: Some(spec.data.clone()),
                ..PropsPatch::default()
            };
            w.apply(DocOp::SetProps {
                id: entry.id,
                patch,
            })?;
        }
        if let Some(e) = self.synth.get_mut(&plan.key) {
            e.role = plan.role;
            e.name = Arc::clone(&plan.name);
            e.plugin = Arc::clone(&plan.plugin);
            e.owner = Arc::clone(&plan.owner);
            e.tainted = plan.tainted;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn update_button(
        &mut self,
        w: &mut DocWriter,
        key: SynthKey,
        host: DocNodeId,
        action: u16,
        name: Arc<str>,
        plugin: Arc<str>,
        owner: Arc<str>,
        tainted: bool,
    ) -> Result<(), DocError> {
        let Some(entry) = self.buttons.get(&key).cloned() else {
            return Ok(());
        };
        let info = SynthInfo {
            key,
            kind: SynthKind::Button { host, action },
            plugin: Arc::clone(&plugin),
            owner: Arc::clone(&owner),
            tainted,
        };
        let secret = self.sensitive_app
            || crate::speakable::secret(w.doc(), entry.parent)
            || crate::speakable::secret(w.doc(), entry.id);
        let spec = synth_spec(
            info.clone(),
            SemRole::Button,
            &name,
            None,
            tainted,
            secret,
            None,
            1,
        );
        let (changed, patched_name, want_flags) = {
            let Some(cur) = w.doc().node(entry.id) else {
                return Ok(());
            };
            let keep = cur.flags.0 & (NodeFlags::BREAK_BEFORE.0 | NodeFlags::CELL_SEP.0);
            let want_flags = NodeFlags(spec.flags.0 | keep);
            let sem_same = cur.data.is_some_and(|d| {
                d.sem.as_deref().is_some_and(|s| {
                    s.sem.role == SemRole::Button && s.name.as_deref() == Some(name.as_ref())
                })
            });
            let changed = cur.role != SemRole::Button
                || cur.flags != want_flags
                || cur.name != Some(name.as_ref())
                || cur.synth() != Some(&info)
                || !sem_same;
            (changed, spec.name.clone(), want_flags)
        };
        if changed {
            let patch = PropsPatch {
                role: Some(SemRole::Button),
                level: Some(0),
                flags: Some(want_flags),
                name: Some(patched_name),
                data: Some(spec.data.clone()),
                ..PropsPatch::default()
            };
            w.apply(DocOp::SetProps {
                id: entry.id,
                patch,
            })?;
        }
        if let Some(b) = self.buttons.get_mut(&key) {
            b.name = name;
            b.plugin = plugin;
            b.owner = owner;
            b.tainted = tainted;
        }
        Ok(())
    }

    /// Reconcile synthetic buttons (ADR-0028/ADR-0029) for every host whose virtual actions
    /// changed or that already has a button.
    fn buttons_pass(
        &mut self,
        w: &mut DocWriter,
        button_hosts: &HashSet<DocNodeId>,
        out: &mut BatchOutcome,
        touched: &mut HashSet<DocNodeId>,
        affected: &mut HashSet<DocNodeId>,
    ) -> Result<(), DocError> {
        let mut host_set: HashSet<DocNodeId> = button_hosts.clone();
        host_set.extend(self.buttons_by_host.keys().copied());
        let mut hosts: Vec<DocNodeId> = host_set.into_iter().collect();
        hosts.sort_unstable_by_key(|id| (id.slot(), id.generation()));
        for host in hosts {
            let (host_alive, desired) = {
                let doc = w.doc();
                match doc.node(host) {
                    Some(v) if doc.is_attached(host) && !crate::speakable::node_is_secret(&v) => {
                        let acts = v
                            .vacts()
                            .map(|va| {
                                va.actions
                                    .iter()
                                    .filter(|a| {
                                        a.show == gorca_model::ShowAs::Button && a.first_party()
                                    })
                                    .cloned()
                                    .collect()
                            })
                            .unwrap_or_default();
                        (true, acts)
                    }
                    _ => (false, Vec::new()),
                }
            };
            let anchor = {
                let doc = w.doc();
                doc.src_of(host).map_or_else(|| host.to_u64(), |s| s.0)
            };
            let obs_parent = if host_alive {
                observed_parent(w.doc(), host)
            } else {
                None
            };
            if host_alive
                && !desired.is_empty()
                && let Some(p) = obs_parent
            {
                affected.insert(p);
            }
            let existing = self.buttons_by_host.get(&host).cloned().unwrap_or_default();
            let mut desired_keys: Vec<SynthKey> = Vec::new();
            for a in &desired {
                let key = SynthKey::new(&a.owner.id, anchor, a.id);
                if desired_keys.contains(&key) {
                    continue;
                }
                let plugin = Arc::clone(&a.owner.id);
                let owner = Arc::clone(&a.owner.name);
                let tainted = a.owner.tainted || !a.owner.first_party;
                let name = Arc::clone(&a.label);
                if let Some(entry) = self.buttons.get(&key).cloned() {
                    if entry.host != host {
                        continue;
                    }
                    if let Some(p) = obs_parent
                        && entry.parent != p
                        && let Some(b) = self.buttons.get_mut(&key)
                    {
                        b.parent = p;
                        affected.insert(p);
                    }
                    if entry.name != name
                        || entry.tainted != tainted
                        || entry.owner != owner
                        || entry.plugin != plugin
                    {
                        self.update_button(
                            w,
                            key,
                            host,
                            a.id,
                            Arc::clone(&name),
                            Arc::clone(&plugin),
                            Arc::clone(&owner),
                            tainted,
                        )?;
                        touched.insert(entry.id);
                    }
                    desired_keys.push(key);
                    continue;
                }
                if !host_alive {
                    continue;
                }
                if w.doc().synth_nodes() as usize >= MAX_SYNTH_NODES {
                    continue;
                }
                let Some(parent) = obs_parent else {
                    continue;
                };
                let info = SynthInfo {
                    key,
                    kind: SynthKind::Button { host, action: a.id },
                    plugin: Arc::clone(&plugin),
                    owner: Arc::clone(&owner),
                    tainted,
                };
                let secret = self.sensitive_app || crate::speakable::secret(w.doc(), parent);
                let spec = synth_spec(info, SemRole::Button, &name, None, tainted, secret, None, 1);
                let o = w.apply(DocOp::InsertSubtree {
                    parent: Some(parent),
                    before: None,
                    subtree: Arc::new(SubtreeSpec::leaf(spec)),
                })?;
                let Some(&id) = o.created.first() else {
                    continue;
                };
                out.created += 1;
                touched.insert(id);
                self.buttons.insert(
                    key,
                    ButtonEntry {
                        id,
                        parent,
                        host,
                        action: a.id,
                        name,
                        plugin,
                        owner,
                        tainted,
                    },
                );
                self.buttons_by_host.entry(host).or_default().push(key);
                affected.insert(parent);
                desired_keys.push(key);
            }
            for key in existing.iter().filter(|k| !desired_keys.contains(k)) {
                if let Some(b) = self.buttons.remove(key) {
                    let p = observed_parent(w.doc(), b.id).unwrap_or(b.parent);
                    affected.insert(p);
                    if w.doc().is_attached(b.parent) {
                        affected.insert(b.parent);
                    }
                }
            }
            if desired_keys.is_empty() {
                self.buttons_by_host.remove(&host);
            } else {
                self.buttons_by_host.insert(host, desired_keys);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn update_checkable(
        &mut self,
        w: &mut DocWriter,
        key: SynthKey,
        host: DocNodeId,
        action: u16,
        name: Arc<str>,
        state: Check,
        plugin: Arc<str>,
        owner: Arc<str>,
        tainted: bool,
    ) -> Result<(), DocError> {
        let Some(entry) = self.checkables.get(&key).cloned() else {
            return Ok(());
        };
        let info = SynthInfo {
            key,
            kind: SynthKind::Checkable { host, action },
            plugin: Arc::clone(&plugin),
            owner: Arc::clone(&owner),
            tainted,
        };
        let secret = self.sensitive_app
            || crate::speakable::secret(w.doc(), entry.parent)
            || crate::speakable::secret(w.doc(), entry.id);
        let (changed, want_flags, spec) = {
            let Some(cur) = w.doc().node(entry.id) else {
                return Ok(());
            };
            let keep = cur.flags.0 & (NodeFlags::BREAK_BEFORE.0 | NodeFlags::CELL_SEP.0);
            let sem_same = cur.data.is_some_and(|d| {
                d.sem.as_deref().is_some_and(|s| {
                    s.sem.role == SemRole::Checkbox
                        && s.sem.check == state
                        && s.name.as_deref() == Some(name.as_ref())
                        && s.known.has(Group::Check)
                })
            });
            let base = cur
                .data
                .and_then(|d| d.sem.as_ref().map(|e| e.sem_rev))
                .unwrap_or(0);
            let next_rev = if sem_same {
                base.max(1)
            } else {
                base.wrapping_add(1).max(1)
            };
            let spec = synth_spec(
                info.clone(),
                SemRole::Checkbox,
                &name,
                None,
                tainted,
                secret,
                Some(state),
                next_rev,
            );
            let want_flags = NodeFlags(spec.flags.0 | keep);
            let changed = cur.role != SemRole::Checkbox
                || cur.flags != want_flags
                || cur.name != Some(name.as_ref())
                || cur.synth() != Some(&info)
                || !sem_same;
            (changed, want_flags, spec)
        };
        if changed {
            let patch = PropsPatch {
                role: Some(SemRole::Checkbox),
                level: Some(0),
                flags: Some(want_flags),
                name: Some(spec.name.clone()),
                data: Some(spec.data.clone()),
                ..PropsPatch::default()
            };
            w.apply(DocOp::SetProps {
                id: entry.id,
                patch,
            })?;
        }
        if let Some(c) = self.checkables.get_mut(&key) {
            c.name = name;
            c.state = state;
            c.plugin = plugin;
            c.owner = owner;
            c.tainted = tainted;
        }
        Ok(())
    }

    /// Reconcile synthetic checkable controls (ADR-0029 r2): one leaf after the host, role
    /// Checkbox, state read-only from the host's fused Check/Select, withheld/dissolved on
    /// unavailable/conflicting state, secret or native checkable duplication.
    #[allow(clippy::too_many_arguments)]
    fn checkables_pass(
        &mut self,
        w: &mut DocWriter,
        button_hosts: &HashSet<DocNodeId>,
        out: &mut BatchOutcome,
        touched: &mut HashSet<DocNodeId>,
        affected: &mut HashSet<DocNodeId>,
    ) -> Result<(), DocError> {
        let mut host_set: HashSet<DocNodeId> = button_hosts.clone();
        host_set.extend(self.checkables_by_host.keys().copied());
        let mut hosts: Vec<DocNodeId> = host_set.into_iter().collect();
        hosts.sort_unstable_by_key(|id| (id.slot(), id.generation()));
        for host in hosts {
            let (host_alive, desired, host_state, host_name) = {
                let doc = w.doc();
                match doc.node(host) {
                    Some(v)
                        if doc.is_attached(host)
                            && !crate::speakable::node_is_secret(&v)
                            && !crate::speakable::secret(doc, host) =>
                    {
                        let action = v.vacts().and_then(|va| {
                            va.actions
                                .iter()
                                .find(|a| {
                                    a.show == gorca_model::ShowAs::Checkbox && a.first_party()
                                })
                                .cloned()
                        });
                        let state = v
                            .data
                            .and_then(|m| m.sem.as_deref())
                            .and_then(checkable_state);
                        let native = doc.subtree(host).any(|n| {
                            doc.node(n).is_some_and(|x| {
                                !x.flags.contains(NodeFlags::HIDDEN)
                                    && is_native_checkable_role(x.role)
                            })
                        });
                        let state = if native { None } else { state };
                        let host_name: Option<Arc<str>> = v
                            .name
                            .map(Arc::from)
                            .or_else(|| v.sem().and_then(|e| e.name.clone()));
                        (
                            action.is_some() && state.is_some(),
                            action,
                            state,
                            host_name,
                        )
                    }
                    _ => (false, None, None, None),
                }
            };
            let desired = match (host_alive, desired, host_state) {
                (true, Some(a), Some(state)) => Some((a, state, host_name)),
                _ => None,
            };
            let anchor = {
                let doc = w.doc();
                doc.src_of(host).map_or_else(|| host.to_u64(), |s| s.0)
            };
            let obs_parent = if host_alive {
                observed_parent(w.doc(), host)
            } else {
                None
            };
            if host_alive
                && desired.is_some()
                && let Some(p) = obs_parent
            {
                affected.insert(p);
            }
            let existing = self
                .checkables_by_host
                .get(&host)
                .cloned()
                .unwrap_or_default();
            let mut desired_keys: Vec<SynthKey> = Vec::new();
            if let Some((a, state, host_name)) = desired {
                let key = SynthKey::new(&a.owner.id, anchor, a.id);
                let plugin = Arc::clone(&a.owner.id);
                let owner = Arc::clone(&a.owner.name);
                let tainted = a.owner.tainted || !a.owner.first_party;
                let name = Arc::<str>::from(checkable_name(a.label.as_ref(), host_name.as_deref()));
                if let Some(entry) = self.checkables.get(&key).cloned() {
                    if entry.host == host {
                        if let Some(p) = obs_parent
                            && entry.parent != p
                            && let Some(c) = self.checkables.get_mut(&key)
                        {
                            c.parent = p;
                            affected.insert(p);
                        }
                        if entry.name != name
                            || entry.state != state
                            || entry.tainted != tainted
                            || entry.owner != owner
                            || entry.plugin != plugin
                        {
                            self.update_checkable(
                                w,
                                key,
                                host,
                                a.id,
                                Arc::clone(&name),
                                state,
                                Arc::clone(&plugin),
                                Arc::clone(&owner),
                                tainted,
                            )?;
                            touched.insert(entry.id);
                        }
                        desired_keys.push(key);
                    }
                } else if host_alive
                    && (w.doc().synth_nodes() as usize) < MAX_SYNTH_NODES
                    && let Some(parent) = obs_parent
                {
                    let info = SynthInfo {
                        key,
                        kind: SynthKind::Checkable { host, action: a.id },
                        plugin: Arc::clone(&plugin),
                        owner: Arc::clone(&owner),
                        tainted,
                    };
                    let secret = self.sensitive_app || crate::speakable::secret(w.doc(), parent);
                    let spec = synth_spec(
                        info,
                        SemRole::Checkbox,
                        &name,
                        None,
                        tainted,
                        secret,
                        Some(state),
                        1,
                    );
                    let o = w.apply(DocOp::InsertSubtree {
                        parent: Some(parent),
                        before: None,
                        subtree: Arc::new(SubtreeSpec::leaf(spec)),
                    })?;
                    let Some(&id) = o.created.first() else {
                        continue;
                    };
                    out.created += 1;
                    touched.insert(id);
                    self.checkables.insert(
                        key,
                        CheckableEntry {
                            id,
                            parent,
                            host,
                            action: a.id,
                            name,
                            state,
                            plugin,
                            owner,
                            tainted,
                        },
                    );
                    self.checkables_by_host.entry(host).or_default().push(key);
                    affected.insert(parent);
                    desired_keys.push(key);
                }
            }
            for key in existing.iter().filter(|k| !desired_keys.contains(k)) {
                if let Some(c) = self.checkables.remove(key) {
                    let p = observed_parent(w.doc(), c.id).unwrap_or(c.parent);
                    affected.insert(p);
                    if w.doc().is_attached(c.parent) {
                        affected.insert(c.parent);
                    }
                }
            }
            if desired_keys.is_empty() {
                self.checkables_by_host.remove(&host);
            } else {
                self.checkables_by_host.insert(host, desired_keys);
            }
        }
        Ok(())
    }

    /// Synthetic nodes pass (ADR-0029): build, re-anchor and dissolve containers and buttons in
    /// the mirror through the same `DocOp`s as every other node.
    fn structure_pass(
        &mut self,
        w: &mut DocWriter,
        sem: &dyn SemLookup,
        button_hosts: &HashSet<DocNodeId>,
        out: &mut BatchOutcome,
        touched: &mut HashSet<DocNodeId>,
        break_parents: &mut HashSet<DocNodeId>,
    ) -> Result<(), DocError> {
        let mut affected: HashSet<DocNodeId> = HashSet::new();
        self.buttons_pass(w, button_hosts, out, touched, &mut affected)?;
        self.checkables_pass(w, button_hosts, out, touched, &mut affected)?;

        // Virtual controls after a host (buttons and at most one checkable), ordered by action id.
        let mut controls_after: HashMap<DocNodeId, Vec<DocNodeId>> = HashMap::new();
        let hosts: HashSet<DocNodeId> = self
            .buttons_by_host
            .keys()
            .chain(self.checkables_by_host.keys())
            .copied()
            .collect();
        for host in hosts {
            let mut controls: Vec<(u16, DocNodeId)> = Vec::new();
            if let Some(keys) = self.buttons_by_host.get(&host) {
                for k in keys {
                    if let Some(b) = self.buttons.get(k)
                        && w.doc().contains(b.id)
                    {
                        controls.push((b.action, b.id));
                    }
                }
            }
            if let Some(keys) = self.checkables_by_host.get(&host) {
                for k in keys {
                    if let Some(c) = self.checkables.get(k)
                        && w.doc().contains(c.id)
                    {
                        controls.push((c.action, c.id));
                    }
                }
            }
            controls.sort_unstable_by_key(|(action, id)| (*action, id.slot(), id.generation()));
            if !controls.is_empty() {
                controls_after.insert(host, controls.into_iter().map(|(_, id)| id).collect());
            }
        }

        let mut parents: HashSet<DocNodeId> = HashSet::new();
        parents.extend(self.synth_by_parent.keys().copied());
        parents.extend(affected.iter().copied());
        for src in sem.structure_parents() {
            if let Some(id) = self.by_src.get(&src).copied()
                && w.doc().is_attached(id)
            {
                parents.insert(id);
            }
        }
        let mut parent_list: Vec<DocNodeId> = parents.into_iter().collect();
        parent_list
            .sort_unstable_by_key(|id| (tree_depth(w.doc(), *id), id.slot(), id.generation()));

        // SN-6 per-owner bound is per scope: existing containers are kept first (up to 64 per
        // owner, deterministic by doc id); new containers are admitted only while the owner has
        // room across every parent. The writer owns all resolved plans, so it enforces the
        // bound for manifest and guest declarations alike.
        let mut owner_counts: HashMap<Arc<str>, usize> = HashMap::new();
        let mut allowed_existing: HashSet<SynthKey> = HashSet::new();
        let mut existing_entries: Vec<(SynthKey, Arc<str>, DocNodeId)> = self
            .synth
            .iter()
            .map(|(k, e)| (*k, Arc::clone(&e.plugin), e.id))
            .collect();
        existing_entries.sort_unstable_by_key(|(_, _, id)| (id.slot(), id.generation()));
        for (key, plugin, _) in existing_entries {
            let count = owner_counts.entry(plugin).or_default();
            if *count < MAX_VGROUPS_PER_OWNER {
                *count += 1;
                allowed_existing.insert(key);
            }
        }
        let mut limit_refused: u64 = 0;

        for parent in parent_list {
            if !w.doc().is_attached(parent) {
                continue;
            }
            let Some(parent_src) = w.doc().src_of(parent) else {
                continue;
            };
            let src_list = self
                .src_children
                .get(&parent_src)
                .cloned()
                .unwrap_or_default();
            let plans = sem.groups(parent_src);

            // Validate the plans against the mirror's published view (SN-1, SN-4, SN-7).
            let mut val: Vec<ValPlan> = Vec::new();
            {
                let doc = w.doc();
                let base_depth = synthetic_ancestor_depth(doc, parent);
                let mut pos_of: HashMap<SrcNodeId, usize> = HashMap::new();
                for (i, s) in src_list.iter().enumerate() {
                    pos_of.entry(*s).or_insert(i);
                }
                for plan in plans {
                    if plan.members.len() < 2 {
                        continue;
                    }
                    let mut poss: Vec<usize> = Vec::with_capacity(plan.members.len());
                    let mut ids: Vec<DocNodeId> = Vec::with_capacity(plan.members.len());
                    let mut ok = true;
                    for m in &plan.members {
                        let (Some(&p), Some(&id)) = (pos_of.get(m), self.by_src.get(m)) else {
                            ok = false;
                            break;
                        };
                        if !doc.contains(id) {
                            ok = false;
                            break;
                        }
                        poss.push(p);
                        ids.push(id);
                    }
                    if !ok || poss.windows(2).any(|x| x[1] != x[0] + 1) {
                        continue;
                    }
                    let lo = poss[0];
                    let hi = poss[poss.len() - 1];
                    if hi - lo + 1 != poss.len() {
                        continue;
                    }
                    if plan.role == SynthRole::List
                        && !ids.iter().all(|id| {
                            doc.node(*id)
                                .is_some_and(|v| v.cats.intersects(Cat::LIST_ITEM))
                        })
                    {
                        continue;
                    }
                    let secret = ids.iter().any(|id| {
                        doc.subtree(*id).any(|n| {
                            doc.node(n)
                                .is_some_and(|v| crate::speakable::node_is_secret(&v))
                        })
                    });
                    if secret {
                        continue;
                    }
                    // Proper nesting only (SN-2); a partial overlap is refused.
                    let mut overlap = false;
                    let mut depth_below = 0u8;
                    for v in &val {
                        if hi < v.lo || lo > v.hi {
                            continue;
                        }
                        if v.lo == lo && v.hi == hi {
                            overlap = true;
                            break;
                        }
                        if v.lo <= lo && hi <= v.hi {
                            depth_below += 1;
                        } else if !(lo <= v.lo && v.hi <= hi) {
                            overlap = true;
                            break;
                        }
                    }
                    let depth = usize::from(base_depth) + usize::from(depth_below) + 1;
                    if overlap {
                        continue;
                    }
                    if depth > usize::from(MAX_SYNTH_DEPTH) {
                        limit_refused += 1;
                        continue;
                    }
                    val.push(ValPlan {
                        plan,
                        lo,
                        hi,
                        member_ids: ids,
                    });
                }
            }

            // A parent whose source list is gone (losing its children) dissolves its levels by
            // hoisting the members back in place.
            let desired_keys: HashSet<SynthKey> = val.iter().map(|v| v.plan.key).collect();
            let existing_keys: Vec<SynthKey> = self
                .synth_by_parent
                .get(&parent)
                .cloned()
                .unwrap_or_default();
            let stale_keys: Vec<SynthKey> = existing_keys
                .iter()
                .copied()
                .filter(|k| !desired_keys.contains(k) || !allowed_existing.contains(k))
                .collect();
            let had_containers = !existing_keys.is_empty();
            let mut stale_live = 0usize;
            for key in &stale_keys {
                if let Some(e) = self.synth.remove(key) {
                    stale_live += 1;
                    if allowed_existing.remove(key)
                        && let Some(count) = owner_counts.get_mut(&e.plugin)
                    {
                        *count = count.saturating_sub(1);
                    }
                    if let Some(v) = self.synth_by_parent.get_mut(&e.parent) {
                        v.retain(|k| k != key);
                        if v.is_empty() {
                            self.synth_by_parent.remove(&e.parent);
                        }
                    }
                }
            }
            if desired_keys.is_empty() && src_list.is_empty() && had_containers && val.is_empty() {
                // Flatten the current mirror children around the (now undesired) containers.
                let mut flat: Vec<ChildSpec> = Vec::new();
                {
                    let doc = w.doc();
                    let mut stack: Vec<DocNodeId> = doc.children(parent).collect::<Vec<_>>();
                    stack.reverse();
                    while let Some(c) = stack.pop() {
                        let synthetic_container = doc
                            .node(c)
                            .and_then(|v| v.synth())
                            .is_some_and(|s| matches!(s.kind, SynthKind::Container { .. }));
                        if synthetic_container {
                            let mut kids: Vec<DocNodeId> = doc.children(c).collect();
                            kids.reverse();
                            stack.extend(kids);
                        } else {
                            flat.push(ChildSpec::Existing(c));
                        }
                    }
                }
                w.apply(DocOp::SyncChildren {
                    parent,
                    desired: flat,
                })?;
                touched.insert(parent);
                break_parents.insert(parent);
                continue;
            }
            if stale_keys.is_empty() && val.is_empty() && !affected.contains(&parent) {
                continue;
            }

            // Ensure every kept container exists (create missing, reuse stable ids, update
            // props) under the SN-6 bound (oldest kept: existing containers first).
            let live_synth = w.doc().synth_nodes() as usize;
            let remaining_existing = live_synth.saturating_sub(stale_live);
            let mut budget = MAX_SYNTH_NODES.saturating_sub(remaining_existing);
            let mut kept: Vec<ValPlan> = Vec::new();
            let mut container_ids: HashMap<SynthKey, DocNodeId> = HashMap::new();
            for vp in val {
                let key = vp.plan.key;
                let existing = self.synth.get(&key).cloned();
                if let Some(entry) = existing {
                    let reusable = {
                        let doc = w.doc();
                        doc.contains(entry.id)
                            && (doc.is_attached(entry.id)
                                || (entry.parent == parent && doc.is_attached(parent)))
                    };
                    if reusable {
                        if entry.parent != parent {
                            if let Some(list) = self.synth_by_parent.get_mut(&entry.parent) {
                                list.retain(|k| *k != key);
                                if list.is_empty() {
                                    self.synth_by_parent.remove(&entry.parent);
                                }
                            }
                            self.synth_by_parent.entry(parent).or_default().push(key);
                            if let Some(e) = self.synth.get_mut(&key) {
                                e.parent = parent;
                            }
                        }
                        self.update_container(w, &vp.plan)?;
                        if let Some(e) = self.synth.get_mut(&key) {
                            e.members.clone_from(&vp.member_ids);
                        }
                        container_ids.insert(key, entry.id);
                        kept.push(vp);
                        continue;
                    }
                    if let Some(e) = self.synth.remove(&key) {
                        if allowed_existing.remove(&key)
                            && let Some(count) = owner_counts.get_mut(&e.plugin)
                        {
                            *count = count.saturating_sub(1);
                        }
                        if let Some(list) = self.synth_by_parent.get_mut(&e.parent) {
                            list.retain(|k| *k != key);
                            if list.is_empty() {
                                self.synth_by_parent.remove(&e.parent);
                            }
                        }
                    }
                }
                let owner_count = owner_counts.get(&vp.plan.plugin).copied().unwrap_or(0);
                if owner_count >= MAX_VGROUPS_PER_OWNER {
                    limit_refused = limit_refused.saturating_add(1);
                    continue;
                }
                if budget == 0 {
                    limit_refused = limit_refused.saturating_add(1);
                    continue;
                }
                if let Some(id) = self.create_container(w, parent, &vp.plan, out, touched)? {
                    budget -= 1;
                    *owner_counts.entry(Arc::clone(&vp.plan.plugin)).or_default() += 1;
                    container_ids.insert(key, id);
                    if let Some(e) = self.synth.get_mut(&key) {
                        e.members.clone_from(&vp.member_ids);
                    }
                    kept.push(vp);
                }
            }

            // Nesting parent of each kept plan (strict containment, recomputed after filtering).
            let mut plan_parent: Vec<Option<usize>> = vec![None; kept.len()];
            for i in 0..kept.len() {
                let (lo, hi) = (kept[i].lo, kept[i].hi);
                let mut best: Option<(usize, usize)> = None;
                for (j, v) in kept.iter().enumerate() {
                    if i == j {
                        continue;
                    }
                    if v.lo <= lo && hi <= v.hi && !(v.lo == lo && v.hi == hi) {
                        let span = v.hi - v.lo;
                        if best.is_none_or(|(s, _)| span < s) {
                            best = Some((span, j));
                        }
                    }
                }
                plan_parent[i] = best.map(|(_, j)| j);
            }

            let children_docs: Vec<Option<DocNodeId>> = src_list
                .iter()
                .map(|s| {
                    self.by_src
                        .get(s)
                        .copied()
                        .filter(|id| w.doc().contains(*id))
                })
                .collect();

            let mut desired: Vec<ChildSpec> = Vec::new();
            let mut container_syncs: Vec<(usize, Vec<ChildSpec>)> = Vec::new();
            if !children_docs.is_empty() {
                compose_synth_children(
                    0,
                    children_docs.len() - 1,
                    None,
                    &kept,
                    &plan_parent,
                    &children_docs,
                    &container_ids,
                    &controls_after,
                    &mut desired,
                    &mut container_syncs,
                );
            }
            // The ordinary child-list sync of this batch may have detached a kept container
            // (its members were hoisted to the parent first): re-attach it so its own children
            // can be synced below, before the final parent sync places it in the run.
            for vp in &kept {
                let cid = container_ids[&vp.plan.key];
                if w.doc().contains(cid) && !w.doc().is_attached(cid) {
                    w.apply(DocOp::AttachSubtree {
                        id: cid,
                        parent,
                        before: None,
                    })?;
                    touched.insert(cid);
                }
            }
            // Fill and nest the containers deepest first, before the parent sync detaches the
            // containers they replace: a member moving out of a dissolved container and a
            // nested container moving under its new parent are still attached when moved.
            for (pi, kids) in container_syncs.into_iter().rev() {
                let cid = container_ids[&kept[pi].plan.key];
                w.apply(DocOp::SyncChildren {
                    parent: cid,
                    desired: kids,
                })?;
                touched.insert(cid);
                break_parents.insert(cid);
            }
            w.apply(DocOp::SyncChildren { parent, desired })?;
            touched.insert(parent);
            break_parents.insert(parent);
            for vp in &kept {
                if let Some(e) = self.synth.get_mut(&vp.plan.key) {
                    e.members.clone_from(&vp.member_ids);
                }
            }
        }
        if limit_refused > 0 {
            self.stats.structure_limit = self.stats.structure_limit.saturating_add(limit_refused);
            sem.note_structure_limit(limit_refused);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)] // one flat update site; grouping the three accumulators would only rename them
    fn update_known(
        w: &mut DocWriter,
        id: DocNodeId,
        n: &SrcNode,
        sem: Option<&Arc<SemEntry>>,
        hidden: bool,
        sensitive_app: bool,
        out: &mut BatchOutcome,
        touched: &mut HashSet<DocNodeId>,
        break_parents: &mut HashSet<DocNodeId>,
    ) -> Result<(), DocError> {
        let doc = w.doc();
        let Some(cur) = doc.node(id) else {
            return Ok(());
        };
        let nested = n.model_role(sem.map(|e| &**e)) == SemRole::DocumentWeb
            && doc.parent(id).is_some_and(|p| Self::nested_doc(doc, p));
        let spec = spec_of_x5(n, nested, sem, sensitive_app, hidden);
        let keep_breaks = cur.flags.0 & (NodeFlags::BREAK_BEFORE.0 | NodeFlags::CELL_SEP.0);
        let new_flags = NodeFlags(without_breaks(spec.flags).0 | keep_breaks);
        let mut patch = PropsPatch::default();
        let mut any = false;
        if cur.role != spec.role {
            patch.role = Some(spec.role);
            any = true;
        }
        if cur.level != spec.level {
            patch.level = Some(spec.level);
            any = true;
        }
        if cur.flags != new_flags {
            let changed = cur.flags.0 ^ new_flags.0;
            if changed & (NodeFlags::BLOCK.0 | NodeFlags::HIDDEN.0) != 0
                && let Some(p) = doc.parent(id)
            {
                break_parents.insert(p);
            }
            patch.flags = Some(new_flags);
            any = true;
        }
        if cur.name != spec.name.as_deref() {
            patch.name = Some(spec.name.clone());
            any = true;
        }
        let old_local = cur.data.and_then(|m| m.local);
        let meta_same = cur.data.is_some_and(|m| {
            m.src == Some(n.id)
                && m.local == n.local
                && m.sem.as_ref() == spec.data.as_ref().and_then(|d| d.sem.as_ref())
                && m.observed_name == n.name
        });
        if !meta_same {
            // The node keeps the input policy and list extent it has: the stage re-resolves
            // them in their own passes.
            let keep_policy = cur.data.and_then(|m| m.policy.clone());
            let keep_extent = cur.data.and_then(|m| m.extent.clone());
            let keep_vacts = cur.data.and_then(|m| m.vacts.clone());
            let keep_synth = cur.data.and_then(|m| m.synth.clone());
            patch.data = Some(
                match (&spec.data, keep_policy, keep_extent, keep_vacts, keep_synth) {
                    (Some(d), p, e, v, s) => Some(Arc::new(NodeData {
                        policy: p,
                        extent: e,
                        vacts: v,
                        synth: s,
                        ..(**d).clone()
                    })),
                    (None, None, None, None, None) => None,
                    (None, p, e, v, s) => Some(Arc::new(NodeData {
                        policy: p,
                        extent: e,
                        vacts: v,
                        synth: s,
                        ..NodeData::default()
                    })),
                },
            );
            any = true;
        }
        let cur_text = cur.text;
        let want_text: Option<&str> = n.text.as_deref();
        let keeps_marker = cur_text == Some("\u{FFFC}") && want_text.is_none();
        let text_changed = !keeps_marker && cur_text != want_text;
        if any {
            w.apply(DocOp::SetProps { id, patch })?;
            touched.insert(id);
        }
        if old_local != n.local {
            if let Some(l) = old_local {
                out.join_del.push(l);
            }
            if let Some(l) = n.local {
                out.join_add.push((l, id));
            }
        }
        if text_changed {
            w.apply(DocOp::SetText {
                id,
                text: n.text.clone(),
            })?;
            touched.insert(id);
        }
        Ok(())
    }

    /// Map the stage's virtual actions to the mirror: every `Sub` target is a `SrcNodeId`; it
    /// becomes a mirror node key only when it lies in the host's attached subtree (depth <= 8)
    /// and is not secret. An action with an invalid target is dropped (VS-5/VS-6).
    fn resolve_vacts(
        doc: &WebDoc,
        host: DocNodeId,
        v: &Arc<gorca_model::VActs>,
        by_src: &HashMap<SrcNodeId, DocNodeId>,
    ) -> gorca_model::VActs {
        let in_subtree = |id: DocNodeId| -> bool {
            if id == host {
                return false;
            }
            let mut cur = Some(id);
            let mut depth = 0u8;
            while let Some(x) = cur {
                if x == host {
                    return (1..=8).contains(&depth);
                }
                if depth >= 8 {
                    return false;
                }
                depth += 1;
                cur = doc.parent(x);
            }
            false
        };
        let ok_node = |id: DocNodeId| -> Option<u64> {
            let view = doc.node(id)?;
            if crate::speakable::node_is_secret(&view)
                || view.synth().is_some()
                || !in_subtree(id)
                || view.data.is_none_or(|m| m.local.is_none())
            {
                return None;
            }
            Some(id.to_u64())
        };
        let map_target = |t: gorca_model::VActTarget| -> Option<gorca_model::VActTarget> {
            match t {
                gorca_model::VActTarget::Sub(s) => {
                    let id = *by_src.get(&SrcNodeId(s))?;
                    Some(gorca_model::VActTarget::Sub(ok_node(id)?))
                }
                other @ (gorca_model::VActTarget::Host
                | gorca_model::VActTarget::SubMatch(_)
                | gorca_model::VActTarget::Awaited) => Some(other),
            }
        };
        let mut actions = Vec::new();
        for a in &v.actions {
            let owner = std::sync::Arc::clone(&a.owner.id);
            let mut b = a.clone();
            let mut ok = true;
            for step in &mut b.steps {
                let r = match step {
                    gorca_model::VActStep::Invoke(t, _)
                    | gorca_model::VActStep::Focus(t)
                    | gorca_model::VActStep::ScrollIntoView(t)
                    | gorca_model::VActStep::Cursor(t) => map_target(*t).map(|x| *t = x),
                    gorca_model::VActStep::Pointer(p) => map_target(p.target)
                        .map(|x| p.target = x)
                        .and_then(|()| match p.aim {
                            gorca_model::VActAim::Outside(t) => map_target(t).map(|x| {
                                p.aim = gorca_model::VActAim::Outside(x);
                            }),
                            gorca_model::VActAim::Centre | gorca_model::VActAim::At { .. } => {
                                Some(())
                            }
                        }),
                    gorca_model::VActStep::Hover(h) => map_target(h.target)
                        .map(|x| h.target = x)
                        .and_then(|()| match h.aim {
                            gorca_model::VActAim::Outside(t) => map_target(t).map(|x| {
                                h.aim = gorca_model::VActAim::Outside(x);
                            }),
                            gorca_model::VActAim::Centre | gorca_model::VActAim::At { .. } => {
                                Some(())
                            }
                        }),
                    gorca_model::VActStep::Keys(_) => Some(()),
                    gorca_model::VActStep::Await(a) => v.selector(&owner, a.selector).map(|_| ()),
                    gorca_model::VActStep::Activate(act) => {
                        map_target(act.target).map(|x| act.target = x)
                    }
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
        gorca_model::VActs {
            actions,
            selectors: v.selectors.clone(),
        }
    }

    /// Make the node's virtual actions `want` (ADR-0028). Not a content change: nothing is marked
    /// touched; the hint is composed from the node's data when next presented.
    fn patch_vacts(
        w: &mut DocWriter,
        id: DocNodeId,
        want: Option<Arc<gorca_model::VActs>>,
    ) -> Result<(), DocError> {
        let Some(data) = w.doc().node(id).and_then(|v| v.data) else {
            return Ok(());
        };
        if data.vacts == want {
            return Ok(());
        }
        let patched = NodeData {
            vacts: want,
            ..data.clone()
        };
        let patch = PropsPatch {
            data: Some(Some(Arc::new(patched))),
            ..PropsPatch::default()
        };
        w.apply(DocOp::SetProps { id, patch })?;
        Ok(())
    }

    /// Make the node's input policy `want` (ADR-0032). A node whose policy already equals it is
    /// left alone.
    fn patch_policy(
        w: &mut DocWriter,
        id: DocNodeId,
        want: Option<Arc<gorca_model::NodePolicy>>,
    ) -> Result<bool, DocError> {
        let Some(data) = w.doc().node(id).and_then(|v| v.data) else {
            return Ok(false);
        };
        if data.policy == want {
            return Ok(false);
        }
        let patched = NodeData {
            policy: want,
            ..data.clone()
        };
        let patch = PropsPatch {
            data: Some(Some(Arc::new(patched))),
            ..PropsPatch::default()
        };
        w.apply(DocOp::SetProps { id, patch })?;
        Ok(true)
    }

    /// Make the node's list extent `want` (ADR-0030 RL-2). The churn suspicion (RL-3) the
    /// document actor set is kept: only the plugin's open-ended claim comes from the bridge.
    fn patch_extent(
        w: &mut DocWriter,
        id: DocNodeId,
        want: Option<Arc<gorca_model::NodeExtent>>,
    ) -> Result<(), DocError> {
        let Some(data) = w.doc().node(id).and_then(|v| v.data) else {
            return Ok(());
        };
        let suspect = data.extent.as_ref().is_some_and(|e| e.suspect);
        let open_ended = want.and_then(|e| e.open_ended.clone());
        let merged = gorca_model::NodeExtent {
            open_ended,
            suspect,
        };
        let next = (!merged.is_empty()).then(|| Arc::new(merged));
        if data.extent == next {
            return Ok(());
        }
        let patched = NodeData {
            extent: next,
            ..data.clone()
        };
        let patch = PropsPatch {
            data: Some(Some(Arc::new(patched))),
            ..PropsPatch::default()
        };
        w.apply(DocOp::SetProps { id, patch })?;
        Ok(())
    }

    /// Mark a list suspect (ADR-0030 RL-3): keep the plugin open-ended claim, set the churn
    /// suspicion bit. A node without a claim gets one.
    fn mark_suspect(w: &mut DocWriter, id: DocNodeId) -> Result<(), DocError> {
        let Some(data) = w.doc().node(id).and_then(|v| v.data) else {
            return Ok(());
        };
        let mut extent = data.extent.as_deref().cloned().unwrap_or_default();
        if extent.suspect {
            return Ok(());
        }
        extent.suspect = true;
        let patched = NodeData {
            extent: Some(Arc::new(extent)),
            ..data.clone()
        };
        let patch = PropsPatch {
            data: Some(Some(Arc::new(patched))),
            ..PropsPatch::default()
        };
        w.apply(DocOp::SetProps { id, patch })?;
        Ok(())
    }

    /// Replace the fused entry in the node's data and re-derive what follows from it: the role,
    /// the heading level and the structural flags, which the browse categories (headings,
    /// landmarks, lists, articles, ...) are a pure function of (DM-4). An add-on fact that changes
    /// the role of a node after the document was built therefore reaches quick navigation, the
    /// position counts and the landmark ancestry through this one place. Cost: one `SetProps`
    /// (the category index updates along the node's path, O(log n)).
    fn patch_sem(
        w: &mut DocWriter,
        id: DocNodeId,
        e: Arc<SemEntry>,
        hidden: bool,
        break_parents: &mut HashSet<DocNodeId>,
        touched: &mut HashSet<DocNodeId>,
    ) -> Result<(), DocError> {
        let doc = w.doc();
        let Some(view) = doc.node(id) else {
            return Ok(());
        };
        let (data, cur_flags, cur_role, cur_level) = match view.data {
            Some(m) => (m, view.flags, view.role, view.level),
            None => return Ok(()),
        };
        let mut patch = PropsPatch::default();
        let mut any = false;
        let flags;
        if data.basis.known {
            let (mut derived, level) = super::flags_sem::flags_from_parts(
                &data.basis,
                &e.sem,
                cur_flags.contains(NodeFlags::FRAME),
            );
            if hidden {
                derived = derived | NodeFlags::HIDDEN;
            }
            let keep = cur_flags.0 & (NodeFlags::BREAK_BEFORE.0 | NodeFlags::CELL_SEP.0);
            flags = NodeFlags(without_breaks(derived).0 | keep);
            if cur_role != e.sem.role {
                patch.role = Some(e.sem.role);
                any = true;
            }
            if cur_level != level {
                patch.level = Some(level);
                any = true;
            }
        } else {
            // A node built without its source facts: only the article flag follows the role.
            let article = data.article_tag || e.sem.role == SemRole::Article;
            flags = if article {
                cur_flags | NodeFlags::ARTICLE
            } else {
                NodeFlags(cur_flags.0 & !NodeFlags::ARTICLE.0)
            };
        }
        if flags != cur_flags {
            let changed = cur_flags.0 ^ flags.0;
            if changed & (NodeFlags::BLOCK.0 | NodeFlags::HIDDEN.0) != 0
                && let Some(p) = doc.parent(id)
            {
                break_parents.insert(p);
            }
            patch.flags = Some(flags);
            any = true;
            if changed & NodeFlags::HIDDEN.0 != 0 {
                touched.insert(id);
            }
        }
        // A later fact (a plugin name, or its retraction) reaches the mirror's name too. Both
        // sides are capped the same way, so an over-long name is not patched again and again.
        let want_name = fused_name(None, Some(&e));
        if view.name != want_name.as_deref() {
            patch.name = Some(want_name);
            any = true;
            // A node that was only its name (or had none) may need, or lose, its anchor.
            touched.insert(id);
        }
        if patch.role.is_some() {
            touched.insert(id);
        }
        if data.sem.as_ref() != Some(&e) {
            let patched = NodeData {
                sem: Some(e),
                ..data.clone()
            };
            patch.data = Some(Some(Arc::new(patched)));
            any = true;
        }
        if any {
            w.apply(DocOp::SetProps { id, patch })?;
        }
        Ok(())
    }

    fn apply_text_edit(
        w: &mut DocWriter,
        id: DocNodeId,
        edit: &TextEdit,
        touched: &mut HashSet<DocNodeId>,
    ) -> Result<(), DocError> {
        let new: Arc<str> = match edit {
            TextEdit::Replace(t) => clip_arc(Some(t)).unwrap_or_else(|| Arc::clone(t)),
            TextEdit::Splice { range, text } => {
                let cur: Vec<char> = w
                    .doc()
                    .node(id)
                    .and_then(|v| v.text)
                    .unwrap_or("")
                    .chars()
                    .collect();
                let s = (range.start as usize).min(cur.len());
                let e = (range.end as usize).clamp(s, cur.len());
                let mut out = String::with_capacity(cur.len() + text.len());
                out.extend(&cur[..s]);
                out.push_str(text);
                out.extend(&cur[e..]);
                {
                    let whole: Arc<str> = Arc::from(out);
                    clip_arc(Some(&whole)).unwrap_or(whole)
                }
            }
        };
        w.apply(DocOp::SetText {
            id,
            text: Some(new),
        })?;
        touched.insert(id);
        Ok(())
    }

    /// FT-4: recompute the break flag of every child of `parent`.
    fn recompute_breaks(w: &mut DocWriter, parent: DocNodeId) -> Result<(), DocError> {
        let doc = w.doc();
        let kids: Vec<DocNodeId> = doc.children(parent).collect();
        let mut flags: Vec<NodeFlags> = kids
            .iter()
            .map(|k| doc.node(*k).map_or(NodeFlags::NONE, |v| v.flags))
            .collect();
        let before = flags.clone();
        assign_breaks(&mut flags);
        let patches: Vec<(DocNodeId, NodeFlags)> = kids
            .iter()
            .zip(before.iter().zip(&flags))
            .filter(|(_, (b, a))| b != a)
            .map(|(k, (_, a))| (*k, *a))
            .collect();
        for (id, f) in patches {
            w.apply(DocOp::SetProps {
                id,
                patch: PropsPatch {
                    flags: Some(f),
                    ..PropsPatch::default()
                },
            })?;
        }
        Ok(())
    }

    /// FT-6: give a control with no text a place in its line, take the marker away again when
    /// the control gains text. Looks at the touched nodes and a few ancestors.
    fn markers(&mut self, w: &mut DocWriter, touched: &HashSet<DocNodeId>) -> Result<(), DocError> {
        let mut cands: HashSet<DocNodeId> = HashSet::new();
        {
            let doc = w.doc();
            for t in touched {
                let mut cur = Some(*t);
                while let Some(id) = cur {
                    if !cands.insert(id) {
                        break;
                    }
                    cur = doc.parent(id);
                }
            }
        }
        // Deepest first, each change applied before the next node is looked at: a button's
        // anchor depends on whether its icon child already carries one.
        let mut order: Vec<(usize, DocNodeId)> = {
            let doc = w.doc();
            cands
                .into_iter()
                .map(|id| {
                    let mut depth = 0usize;
                    let mut cur = doc.parent(id);
                    while let Some(p) = cur {
                        depth += 1;
                        cur = doc.parent(p);
                    }
                    (depth, id)
                })
                .collect()
        };
        order.sort_by_key(|(depth, _)| std::cmp::Reverse(*depth));
        for (_, id) in order {
            let op = {
                let doc = w.doc();
                let Some(v) = doc.node(id) else {
                    self.anchored.remove(&id);
                    continue;
                };
                // A synthetic container has no text of its own (SN-3): no anchor, no marker.
                if v.synth()
                    .is_some_and(|s| matches!(s.kind, SynthKind::Container { .. }))
                {
                    continue;
                }
                let ours = self.anchored.contains(&id);
                let is_marker_role = marker_role(v.role);
                let qualifies = !v.flags.contains(NodeFlags::HIDDEN)
                    && (is_marker_role
                        || (name_only_role(v.role, v.name) && !inside_unrendered(doc, id)));
                if qualifies {
                    // A leaf that already has its anchor stays as it is.
                    if ours && v.text == Some("\u{FFFC}") && doc.first_child(id).is_none() {
                        continue;
                    }
                    let Some((s, e)) = doc.subtree_text_range(id) else {
                        continue;
                    };
                    let own = doc.own_len(id).unwrap_or(0);
                    // MI-1: what the descendants contribute counts only if a user could land on
                    // it: a line break or white space (a block icon such as a canvas) is no
                    // anchor. Read in small pieces: a named landmark over a big page stops at
                    // the first word.
                    let descendants = has_visible_text(doc, s.saturating_add(own), e);
                    let has_marker = v.text == Some("\u{FFFC}");
                    let own_text_empty = v.text.is_none_or(str::is_empty);
                    if !descendants && own_text_empty {
                        if !is_marker_role {
                            self.anchored.insert(id);
                        }
                        DocOp::SetText {
                            id,
                            text: Some(Arc::from("\u{FFFC}")),
                        }
                    } else if descendants && has_marker && (is_marker_role || ours) {
                        self.anchored.remove(&id);
                        DocOp::SetText { id, text: None }
                    } else {
                        continue;
                    }
                } else {
                    // The name went away, the role changed, the node is hidden or now sits where
                    // NVDA renders no children: an anchor we made goes with it.
                    self.anchored.remove(&id);
                    if ours && v.text == Some("\u{FFFC}") {
                        DocOp::SetText { id, text: None }
                    } else {
                        continue;
                    }
                }
            };
            w.apply(op)?;
        }
        Ok(())
    }

    /// Free every detached subtree and forget its ids and transport keys.
    fn reap(&mut self, w: &mut DocWriter, out: &mut BatchOutcome) -> Result<(), DocError> {
        let roots: Vec<DocNodeId> = w.doc().detached_roots().collect();
        if roots.is_empty() {
            return Ok(());
        }
        {
            let doc = w.doc();
            for r in &roots {
                for id in doc.subtree(*r) {
                    self.anchored.remove(&id);
                    let synth_key = doc.node(id).and_then(|v| v.synth()).map(|s| s.key);
                    if let Some(m) = doc.node(id).and_then(|v| v.data) {
                        if let Some(s) = m.src {
                            if self.by_src.get(&s) == Some(&id) {
                                self.by_src.remove(&s);
                            }
                            self.src_children.remove(&s);
                        }
                        if let Some(l) = m.local {
                            out.join_del.push(l);
                        }
                    }
                    if let Some(key) = synth_key {
                        if let Some(e) = self.synth.remove(&key) {
                            if let Some(v) = self.synth_by_parent.get_mut(&e.parent) {
                                v.retain(|k| *k != key);
                                if v.is_empty() {
                                    self.synth_by_parent.remove(&e.parent);
                                }
                            }
                        } else if let Some(b) = self.buttons.remove(&key)
                            && let Some(v) = self.buttons_by_host.get_mut(&b.host)
                        {
                            v.retain(|k| *k != key);
                            if v.is_empty() {
                                self.buttons_by_host.remove(&b.host);
                            }
                        } else if let Some(c) = self.checkables.remove(&key)
                            && let Some(v) = self.checkables_by_host.get_mut(&c.host)
                        {
                            v.retain(|k| *k != key);
                            if v.is_empty() {
                                self.checkables_by_host.remove(&c.host);
                            }
                        }
                    }
                }
            }
        }
        w.apply(DocOp::Reap { id: None })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_doc::web::channel;
    use gorca_doc_source_api::web_attrs;
    use gorca_model::{Role, StateSet};

    fn n(id: u64, role: Role) -> SrcNode {
        SrcNode {
            id: SrcNodeId(id),
            role,
            states: StateSet::VISIBLE | StateSet::SHOWING | StateSet::ENABLED,
            name: None,
            text: None,
            attrs: smallvec::SmallVec::default(),
            local: Some(LocalId(id + 1000)),
            rec: None,
            synth_role: gorca_model::testing::sem_role(role),
        }
    }

    fn txt(id: u64, text: &str) -> SrcNode {
        let mut x = n(id, Role::StaticText);
        x.text = Some(Arc::from(text));
        x.local = None;
        x
    }

    fn with_display(mut x: SrcNode, d: &str) -> SrcNode {
        x.attrs.push((web_attrs::DISPLAY, Arc::from(d)));
        x
    }

    fn list(parent: u64, kids: &[u64]) -> DocDelta {
        DocDelta::Children {
            parent: SrcNodeId(parent),
            children: kids.iter().map(|k| SrcNodeId(*k)).collect(),
        }
    }

    /// body(1) -> [h1(2) -> "Title"(3), p(4) -> ["Hello "(5), a(6) -> "link"(7), " tail"(8)]]
    fn page() -> Vec<DocDelta> {
        let mut h1 = with_display(n(2, Role::Heading), "block");
        h1.attrs.push((web_attrs::LEVEL, Arc::from("1")));
        vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                h1,
                txt(3, "Title"),
                with_display(n(4, Role::Paragraph), "block"),
                txt(5, "Hello "),
                with_display(n(6, Role::Link), "inline"),
                txt(7, "link"),
                txt(8, " tail"),
            ]),
            list(1, &[2, 4]),
            list(2, &[3]),
            list(4, &[5, 6, 8]),
            list(6, &[7]),
            DocDelta::Settled { batch: 1 },
        ]
    }

    #[test]
    fn first_batch_builds_the_tree_with_block_breaks_and_joins() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let o = t.apply(&mut w, page()).unwrap();
        assert_eq!(o.created, 8);
        assert_eq!(o.join_add.len(), 4, "only real nodes have a transport key");
        assert!(w.publish());
        r.with(|d| {
            assert!(d.validate().is_ok());
            assert_eq!(d.len(), 8);
            // h1 and p are blocks: a break before each; the link and the tail are inline.
            assert_eq!(d.text_in(0, d.text_len()), "\nTitle\nHello link tail");
        });
        // Every real node is reachable through its src id.
        assert!(t.id_of(SrcNodeId(6)).is_some());
        assert_eq!(t.known(), 8);
        // Joined keys name the right nodes.
        let (_, link_id) = o
            .join_add
            .iter()
            .find(|(l, _)| *l == LocalId(1006))
            .copied()
            .unwrap();
        r.with(|d| assert_eq!(d.node(link_id).map(|v| v.role), Some(SemRole::Link)));
    }

    #[test]
    fn a_text_edit_and_an_inserted_sibling_are_applied_in_place() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, page()).unwrap();
        w.publish();
        let tail_before = t.id_of(SrcNodeId(8)).unwrap();
        // " tail" becomes " end"; a new block paragraph follows.
        let o = t
            .apply(
                &mut w,
                vec![
                    DocDelta::Upsert(vec![
                        txt(8, " end"),
                        with_display(n(9, Role::Paragraph), "block"),
                        txt(10, "More"),
                    ]),
                    list(1, &[2, 4, 9]),
                    list(9, &[10]),
                    DocDelta::Settled { batch: 2 },
                ],
            )
            .unwrap();
        assert_eq!(o.created, 2);
        w.publish();
        assert_eq!(t.id_of(SrcNodeId(8)), Some(tail_before), "id kept");
        r.with(|d| {
            assert!(d.validate().is_ok());
            assert_eq!(d.text_in(0, d.text_len()), "\nTitle\nHello link end\nMore");
        });
    }

    #[test]
    fn removal_reaps_the_subtree_and_forgets_its_keys() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, page()).unwrap();
        w.publish();
        let o = t
            .apply(
                &mut w,
                vec![
                    list(4, &[5, 8]),
                    DocDelta::Removed(vec![SrcNodeId(6), SrcNodeId(7)]),
                    DocDelta::Settled { batch: 2 },
                ],
            )
            .unwrap();
        w.publish();
        assert_eq!(o.join_del, vec![LocalId(1006)], "only the link had a key");
        assert!(t.id_of(SrcNodeId(6)).is_none());
        assert!(t.id_of(SrcNodeId(7)).is_none());
        r.with(|d| {
            assert!(d.validate().is_ok());
            assert_eq!(d.len(), 6);
            assert_eq!(d.detached_len(), 0);
            assert_eq!(d.text_in(0, d.text_len()), "\nTitle\nHello  tail");
        });
    }

    #[test]
    fn a_listed_child_without_an_upsert_is_a_placeholder_filled_later() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        // Progressive build: the first block names node 3 but does not carry it.
        t.apply(
            &mut w,
            vec![
                DocDelta::Reset {
                    root: SrcNodeId(1),
                    nav_id: 1,
                },
                DocDelta::Upsert(vec![n(1, Role::DocumentWeb), n(2, Role::Paragraph)]),
                list(1, &[2, 3]),
                DocDelta::Settled { batch: 1 },
            ],
        )
        .unwrap();
        w.publish();
        let ph = t.id_of(SrcNodeId(3)).unwrap();
        r.with(|d| assert_eq!(d.node(ph).map(|v| v.role), Some(SemRole::Unknown)));
        // The later block fills it in place and gives it a child.
        t.apply(
            &mut w,
            vec![
                DocDelta::Upsert(vec![n(3, Role::Heading), txt(4, "late")]),
                list(3, &[4]),
                DocDelta::Settled { batch: 2 },
            ],
        )
        .unwrap();
        w.publish();
        assert_eq!(t.id_of(SrcNodeId(3)), Some(ph));
        r.with(|d| {
            assert_eq!(d.node(ph).map(|v| v.role), Some(SemRole::Heading));
            assert!(d.text_in(0, d.text_len()).ends_with("late"));
            assert!(d.validate().is_ok());
        });
    }

    #[test]
    fn a_reset_replaces_the_tree_in_the_same_arena() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, page()).unwrap();
        w.publish();
        let root = r.with(WebDoc::root).unwrap();
        let old_h = t.id_of(SrcNodeId(2)).unwrap();
        let o = t
            .apply(
                &mut w,
                vec![
                    DocDelta::Reset {
                        root: SrcNodeId(100),
                        nav_id: 2,
                    },
                    DocDelta::Upsert(vec![
                        with_display(n(100, Role::DocumentWeb), "block"),
                        with_display(n(101, Role::Paragraph), "block"),
                        txt(102, "new page"),
                    ]),
                    list(100, &[101]),
                    list(101, &[102]),
                    DocDelta::Settled { batch: 1 },
                ],
            )
            .unwrap();
        assert!(o.reset);
        w.publish();
        r.with(|d| {
            assert_eq!(d.root(), Some(root), "the root node survives");
            assert!(!d.contains(old_h), "old ids are Gone");
            assert_eq!(d.text_in(0, d.text_len()), "\nnew page");
            assert!(d.validate().is_ok());
        });
        assert!(t.id_of(SrcNodeId(2)).is_none());
        assert_eq!(t.id_of(SrcNodeId(100)), Some(root));
        assert!(
            o.join_del.contains(&LocalId(1006)),
            "old keys leave the join"
        );
    }

    /// MI-1: a button whose only descendant is a block with no text (a canvas icon) contributes
    /// nothing but a line break, so it needs its own anchor or arrows skip it.
    #[test]
    fn a_button_holding_only_a_textless_block_keeps_an_anchor() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        t.apply(
            &mut w,
            vec![
                DocDelta::Reset {
                    root: SrcNodeId(1),
                    nav_id: 1,
                },
                DocDelta::Upsert(vec![
                    n(1, Role::DocumentWeb),
                    with_display(n(2, Role::Button), "inline"),
                    with_display(n(3, Role::Unknown), "block"),
                ]),
                list(1, &[2]),
                list(2, &[3]),
                DocDelta::Settled { batch: 1 },
            ],
        )
        .unwrap();
        w.publish();
        r.with(|d| {
            let text = d.text_in(0, d.text_len());
            assert!(text.contains("\u{FFFC}"), "{text:?}");
        });
    }

    #[test]
    fn controls_without_text_get_a_marker_and_lose_it_with_a_label() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        t.apply(
            &mut w,
            vec![
                DocDelta::Reset {
                    root: SrcNodeId(1),
                    nav_id: 1,
                },
                DocDelta::Upsert(vec![
                    n(1, Role::DocumentWeb),
                    with_display(n(2, Role::CheckBox), "inline"),
                ]),
                list(1, &[2]),
                DocDelta::Settled { batch: 1 },
            ],
        )
        .unwrap();
        w.publish();
        r.with(|d| assert_eq!(d.text_in(0, d.text_len()), "\u{FFFC}"));
        // The button gains a text child: the marker goes away.
        t.apply(
            &mut w,
            vec![
                DocDelta::Upsert(vec![txt(3, "OK")]),
                list(2, &[3]),
                DocDelta::Settled { batch: 2 },
            ],
        )
        .unwrap();
        w.publish();
        r.with(|d| assert_eq!(d.text_in(0, d.text_len()), "OK"));
        // An unrelated upsert of the checkbox (no text) must not bring the marker back.
        t.apply(
            &mut w,
            vec![
                DocDelta::Upsert(vec![n(2, Role::CheckBox)]),
                DocDelta::Settled { batch: 3 },
            ],
        )
        .unwrap();
        w.publish();
        r.with(|d| assert_eq!(d.text_in(0, d.text_len()), "OK"));
    }

    fn named(mut x: SrcNode, name: &str) -> SrcNode {
        x.name = Some(Arc::from(name));
        x
    }

    /// A node with a name and no content presents its name (an anchor the cursor and quick
    /// navigation can land on); one with content of its own does not get a second copy.
    #[test]
    fn a_named_node_without_content_gets_an_anchor_whatever_its_role() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        t.apply(
            &mut w,
            vec![
                DocDelta::Reset {
                    root: SrcNodeId(1),
                    nav_id: 1,
                },
                DocDelta::Upsert(vec![
                    n(1, Role::DocumentWeb),
                    with_display(named(n(2, Role::ListItem), "Alice, 10:42, hello"), "block"),
                    with_display(named(n(3, Role::Panel), "Bob, 10:43, hi"), "block"),
                    with_display(named(n(4, Role::Link), "Reply"), "inline"),
                    txt(5, "Reply"),
                    with_display(n(6, Role::ListItem), "block"),
                ]),
                list(1, &[2, 3, 4, 6]),
                list(4, &[5]),
                DocDelta::Settled { batch: 1 },
            ],
        )
        .unwrap();
        w.publish();
        r.with(|d| {
            // Two named empties and the unnamed empty item (no anchor); the named link has text.
            assert_eq!(d.text_in(0, d.text_len()), "\n\u{FFFC}\n\u{FFFC}\nReply\n");
        });
        // The item gains content: the anchor goes away.
        t.apply(
            &mut w,
            vec![
                DocDelta::Upsert(vec![txt(7, "Alice: hello")]),
                list(2, &[7]),
                DocDelta::Settled { batch: 2 },
            ],
        )
        .unwrap();
        w.publish();
        r.with(|d| {
            let text = d.text_in(0, d.text_len());
            assert_eq!(text, "\nAlice: hello\n\u{FFFC}\nReply\n");
        });
    }

    struct Fixed(HashMap<SrcNodeId, Arc<SemEntry>>);

    impl SemLookup for Fixed {
        fn sem(&self, src: SrcNodeId) -> Option<Arc<SemEntry>> {
            self.0.get(&src).cloned()
        }
    }

    fn entry_named(name: Option<&str>) -> Arc<SemEntry> {
        let mut e = SemEntry::default();
        e.sem.role = SemRole::Button;
        e.name = name.map(Arc::from);
        Arc::new(e)
    }

    /// A plugin name reaches the mirror, and its retraction takes it away again; an over-long
    /// name is capped once and not patched again.
    #[test]
    fn a_retracted_plugin_name_leaves_the_mirror() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![n(1, Role::DocumentWeb), n(2, Role::Button)]),
            list(1, &[2]),
            DocDelta::Settled { batch: 1 },
        ];
        let name_of = |r: &gorca_doc::web::DocRead| {
            r.with(|d| {
                d.preorder()
                    .filter_map(|id| d.node(id))
                    .find(|v| v.role == SemRole::Button)
                    .map(|v| v.name.map(str::to_owned))
            })
        };
        let with = |e: Arc<SemEntry>| Fixed(HashMap::from([(SrcNodeId(2), e)]));
        t.apply_fused(&mut w, batch, &with(entry_named(Some("Plugin"))), &[])
            .unwrap();
        w.publish();
        assert_eq!(name_of(&r), Some(Some("Plugin".to_owned())));
        let o = t
            .apply_fused(
                &mut w,
                vec![DocDelta::Settled { batch: 2 }],
                &with(entry_named(None)),
                &[SrcNodeId(2)],
            )
            .unwrap();
        w.publish();
        assert_eq!(name_of(&r), Some(None), "retracted: {o:?}");
        // An over-long name is capped; the same entry again changes nothing.
        let long = "x".repeat(gorca_doc_source_api::limits::MAX_NAME_BYTES + 50);
        let lookup = with(entry_named(Some(&long)));
        t.apply_fused(
            &mut w,
            vec![DocDelta::Settled { batch: 3 }],
            &lookup,
            &[SrcNodeId(2)],
        )
        .unwrap();
        w.publish();
        let again = t
            .apply_fused(
                &mut w,
                vec![DocDelta::Settled { batch: 4 }],
                &lookup,
                &[SrcNodeId(2)],
            )
            .unwrap();
        assert!(again.touched.is_empty(), "re-patched: {again:?}");
        r.with(|d| {
            let len = d
                .preorder()
                .filter_map(|id| d.node(id))
                .find(|v| v.role == SemRole::Button)
                .and_then(|v| v.name.map(str::len))
                .unwrap();
            assert!(len <= gorca_doc_source_api::limits::MAX_NAME_BYTES);
        });
    }

    #[test]
    fn a_batch_the_mirror_rejects_resyncs_the_maps() {
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, page()).unwrap();
        // A list that names a node twice is rejected before it changes anything.
        let e = t.apply(
            &mut w,
            vec![list(4, &[5, 5]), DocDelta::Settled { batch: 2 }],
        );
        assert!(e.is_err());
        assert_eq!(t.stats().rejected, 1);
        assert_eq!(t.known(), 8, "maps rebuilt from the mirror");
        assert!(w.doc().validate().is_ok());
    }

    #[test]
    fn nodes_moved_between_parents_keep_their_ids() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, page()).unwrap();
        w.publish();
        let link = t.id_of(SrcNodeId(6)).unwrap();
        // The link moves from the paragraph to the heading.
        t.apply(
            &mut w,
            vec![
                list(4, &[5, 8]),
                list(2, &[3, 6]),
                DocDelta::Settled { batch: 2 },
            ],
        )
        .unwrap();
        w.publish();
        assert_eq!(t.id_of(SrcNodeId(6)), Some(link));
        r.with(|d| {
            assert!(d.validate().is_ok());
            assert_eq!(d.parent(link), t.id_of(SrcNodeId(2)));
            assert_eq!(d.text_in(0, d.text_len()), "\nTitlelink\nHello  tail");
        });
    }

    #[test]
    fn break_assignment_follows_block_neighbours() {
        let mut f = vec![
            NodeFlags::NONE,
            NodeFlags::BLOCK,
            NodeFlags::NONE,
            NodeFlags::NONE,
            NodeFlags::BLOCK | NodeFlags::HIDDEN,
            NodeFlags::NONE,
        ];
        assign_breaks(&mut f);
        let bb: Vec<bool> = f
            .iter()
            .map(|x| x.contains(NodeFlags::BREAK_BEFORE))
            .collect();
        assert_eq!(bb, vec![false, true, true, false, false, false]);
    }

    fn chain(n: u64) -> Vec<DocDelta> {
        let mut nodes = vec![n_doc()];
        let mut lists = Vec::new();
        for i in 2..=n {
            nodes.push(n_with(i, Role::Panel));
            lists.push(list(i - 1, &[i]));
        }
        let mut d = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(nodes),
        ];
        d.extend(lists);
        d.push(DocDelta::Settled { batch: 1 });
        d
    }

    fn n_doc() -> SrcNode {
        n_with(1, Role::DocumentWeb)
    }

    fn n_with(id: u64, role: Role) -> SrcNode {
        n(id, role)
    }

    #[test]
    fn a_hundred_thousand_deep_chain_is_cut_at_the_depth_cap_without_touching_the_stack() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        // Built on the default test-thread stack: any recursion over the page would overflow.
        t.apply(&mut w, chain(100_000)).unwrap();
        w.publish();
        r.with(|d| {
            assert!(d.validate().is_ok());
            assert_eq!(
                d.len(),
                MAX_DEPTH as usize + 1,
                "root plus MAX_DEPTH levels"
            );
        });
        assert_eq!(t.stats().truncated, 1);
        // Dropping the writer and reader (deep specs, deep tree) is safe too.
        drop(w);
        drop(r);
    }

    #[test]
    fn a_chain_grown_one_level_per_batch_stops_at_the_cap() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, chain(2)).unwrap();
        for i in 3..(u64::from(MAX_DEPTH) + 40) {
            t.apply(
                &mut w,
                vec![
                    DocDelta::Upsert(vec![n(i, Role::Panel)]),
                    list(i - 1, &[i]),
                    DocDelta::Settled { batch: i },
                ],
            )
            .unwrap();
        }
        w.publish();
        r.with(|d| {
            assert!(d.validate().is_ok());
            assert_eq!(d.len(), MAX_DEPTH as usize + 1);
        });
        assert!(t.stats().truncated > 0);
    }

    #[test]
    fn parent_child_cycles_in_the_source_terminate() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        // 1 -> 2 -> 3 -> 2 (a cycle) and 4 listing itself.
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                n(1, Role::DocumentWeb),
                n(2, Role::Panel),
                n(3, Role::Panel),
                n(4, Role::Panel),
            ]),
            list(1, &[2, 4]),
            list(2, &[3]),
            list(3, &[2]),
            list(4, &[4]),
            DocDelta::Settled { batch: 1 },
        ];
        // Either applied (each list is consumed once) or rejected whole; never a hang or a panic.
        let _ = t.apply(&mut w, batch);
        w.publish();
        r.with(|d| assert!(d.validate().is_ok()));
        // A later batch that closes a cycle through the mirror is rejected by the ops.
        let again = t.apply(&mut w, vec![list(3, &[1]), DocDelta::Settled { batch: 2 }]);
        w.publish();
        r.with(|d| assert!(d.validate().is_ok()));
        let _ = again;
    }

    // ---- M1/M2: the caps hold for moves, fan-out, pending lists and text ----------------

    fn max_depth(d: &WebDoc) -> u32 {
        d.preorder()
            .map(|id| {
                let mut k = 0;
                let mut c = d.parent(id);
                while let Some(p) = c {
                    k += 1;
                    c = d.parent(p);
                }
                k
            })
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn moving_a_subtree_under_a_deep_node_cannot_pass_the_depth_cap() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let len = u64::from(MAX_DEPTH) - 1;
        let mut nodes = vec![n(1, Role::DocumentWeb)];
        let mut lists = Vec::new();
        for base in [10u64, 100_000] {
            for i in 0..len {
                nodes.push(n(base + i, Role::Panel));
                if i > 0 {
                    lists.push(list(base + i - 1, &[base + i]));
                }
            }
        }
        let mut b = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(nodes),
            list(1, &[10, 100_000]),
        ];
        b.extend(lists);
        b.push(DocDelta::Settled { batch: 1 });
        t.apply(&mut w, b).unwrap();
        w.publish();
        let cut_before = t.stats().truncated;
        t.apply(
            &mut w,
            vec![
                list(1, &[10]),
                list(10 + len - 1, &[100_000]),
                DocDelta::Settled { batch: 2 },
            ],
        )
        .unwrap();
        w.publish();
        assert!(
            r.with(max_depth) <= MAX_DEPTH,
            "depth {}",
            r.with(max_depth)
        );
        assert!(t.stats().truncated > cut_before, "the cut is counted");
    }

    #[test]
    fn a_fan_out_beyond_the_child_cap_is_cut_and_counted() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let k = (MAX_CHILDREN + 25) as u64;
        let mut nodes = vec![n(1, Role::DocumentWeb)];
        nodes.extend((2..2 + k).map(|i| n(i, Role::Panel)));
        let kids: Vec<u64> = (2..2 + k).collect();
        t.apply(
            &mut w,
            vec![
                DocDelta::Reset {
                    root: SrcNodeId(1),
                    nav_id: 1,
                },
                DocDelta::Upsert(nodes),
                list(1, &kids),
                DocDelta::Settled { batch: 1 },
            ],
        )
        .unwrap();
        w.publish();
        assert_eq!(r.with(WebDoc::len), MAX_CHILDREN + 1);
        assert_eq!(t.stats().truncated, 25);
    }

    #[test]
    fn parked_child_lists_are_bounded_by_total_ids() {
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, chain(2)).unwrap();
        let huge: Vec<u64> = (1_000_000..1_000_000 + 1_000_000).collect();
        for b in 0..6 {
            t.apply(
                &mut w,
                vec![
                    list(9_000_000 + b, &huge),
                    DocDelta::Settled { batch: 2 + b },
                ],
            )
            .unwrap();
        }
        let ids: usize = t.deferred.values().map(Vec::len).sum();
        assert!(ids + t.orphans.len() <= MAX_PENDING, "{ids} ids parked");
        assert!(t.stats().orphans_dropped > 0);
    }

    #[test]
    fn node_text_is_clipped_to_the_byte_cap() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut x = n(2, Role::StaticText);
        x.text = Some(Arc::from("é".repeat(MAX_NODE_TEXT_BYTES)));
        t.apply(
            &mut w,
            vec![
                DocDelta::Reset {
                    root: SrcNodeId(1),
                    nav_id: 1,
                },
                DocDelta::Upsert(vec![n(1, Role::DocumentWeb), x]),
                list(1, &[2]),
                DocDelta::Settled { batch: 1 },
            ],
        )
        .unwrap();
        w.publish();
        let len = r.with(|d| d.text_len() as usize);
        assert!(len <= MAX_NODE_TEXT_BYTES, "{len} scalars");
        assert!(t.stats().text_clipped >= 1);
    }

    // ---- re-review N4: the caps hold inside one batch --------------------------------------

    #[test]
    fn one_list_of_new_subtrees_cannot_pass_the_node_cap() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, chain(2)).unwrap();
        w.publish();
        let kids_n = 60_000u64;
        let per = 9u64;
        let mut nodes = Vec::new();
        let mut b = Vec::new();
        let mut kids = Vec::new();
        for i in 0..kids_n {
            let c = 10_000_000 + i * 100;
            kids.push(c);
            nodes.push(n(c, Role::Panel));
            let g: Vec<u64> = (1..=per).map(|j| c + j).collect();
            for &x in &g {
                nodes.push(n(x, Role::Panel));
            }
            b.push(list(c, &g));
        }
        let mut batch = vec![DocDelta::Upsert(nodes), list(2, &kids)];
        batch.extend(b);
        batch.push(DocDelta::Settled { batch: 2 });
        t.apply(&mut w, batch).unwrap();
        w.publish();
        let len = r.with(WebDoc::len);
        assert!(len <= MAX_DOC_NODES, "cap passed: {len}");
        assert!(t.stats().truncated > 0);
    }

    #[test]
    fn parked_lists_and_orphans_share_one_pending_budget() {
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, chain(2)).unwrap();
        let orphans: Vec<SrcNode> = (0..MAX_PENDING as u64)
            .map(|i| n(50_000_000 + i, Role::Panel))
            .collect();
        let l1: Vec<u64> = (0..MAX_CHILDREN as u64).map(|i| 1_000_000 + i).collect();
        let l2: Vec<u64> = (0..MAX_CHILDREN as u64).map(|i| 2_000_000 + i).collect();
        for b in 0..3u64 {
            let mut batch = vec![list(9_000_000, &l1), list(9_000_001, &l2)];
            if b == 0 {
                batch.insert(0, DocDelta::Upsert(orphans.clone()));
            }
            batch.push(DocDelta::Settled { batch: 2 + b });
            t.apply(&mut w, batch).unwrap();
        }
        let ids: usize = t.deferred.values().map(Vec::len).sum();
        assert!(
            ids + t.orphans.len() <= MAX_PENDING,
            "{ids} + {}",
            t.orphans.len()
        );
    }

    /// A lookup whose answer a test changes between batches.
    struct Swap(std::cell::RefCell<Arc<SemEntry>>);

    impl SemLookup for Swap {
        fn sem(&self, _: SrcNodeId) -> Option<Arc<SemEntry>> {
            Some(Arc::clone(&self.0.borrow()))
        }
    }

    fn entry_with(role: gorca_model::sem::SemRole) -> Arc<SemEntry> {
        let mut e = SemEntry::default();
        e.sem.role = role;
        Arc::new(e)
    }

    fn article_flag(w: &mut DocWriter, t: &Translator) -> bool {
        let id = t.id_of(SrcNodeId(2)).unwrap();
        w.doc()
            .node(id)
            .is_some_and(|v| v.flags.contains(NodeFlags::ARTICLE))
    }

    fn article_node(tag: &str) -> SrcNode {
        let mut x = n(2, Role::Paragraph);
        let r = gorca_model::sem::SrcRecord {
            tag: gorca_model::sem::TagName::new(tag).0,
            ..Default::default()
        };
        x.rec = Some(Arc::new(r));
        x
    }

    fn article_batch(tag: &str) -> Vec<DocDelta> {
        vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![n(1, Role::DocumentWeb), article_node(tag)]),
            list(1, &[2]),
            DocDelta::Settled { batch: 1 },
        ]
    }

    #[test]
    fn a_real_article_keeps_its_flag_through_a_patch_and_a_re_spec() {
        use gorca_model::sem::SemRole;
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        let lookup = Swap(std::cell::RefCell::new(entry_with(SemRole::Article)));
        t.apply_fused(&mut w, article_batch("article"), &lookup, &[])
            .unwrap();
        assert!(article_flag(&mut w, &t), "initially");
        // An add-on patch takes the role away: the page's own <article> stays one.
        *lookup.0.borrow_mut() = entry_with(SemRole::Generic);
        t.apply_fused(&mut w, vec![], &lookup, &[SrcNodeId(2)])
            .unwrap();
        assert!(article_flag(&mut w, &t), "after the patch");
        // The node is rebuilt from its source: the tag gives it back, no flip-flop.
        t.apply_fused(
            &mut w,
            vec![
                DocDelta::Upsert(vec![article_node("article")]),
                DocDelta::Settled { batch: 2 },
            ],
            &lookup,
            &[],
        )
        .unwrap();
        assert!(article_flag(&mut w, &t), "after the re-spec");
    }

    #[test]
    fn an_article_made_by_the_role_alone_loses_the_flag_with_the_role() {
        use gorca_model::sem::SemRole;
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        let lookup = Swap(std::cell::RefCell::new(entry_with(SemRole::Article)));
        t.apply_fused(&mut w, article_batch("div"), &lookup, &[])
            .unwrap();
        assert!(article_flag(&mut w, &t));
        *lookup.0.borrow_mut() = entry_with(SemRole::Generic);
        t.apply_fused(&mut w, vec![], &lookup, &[SrcNodeId(2)])
            .unwrap();
        assert!(!article_flag(&mut w, &t));
    }

    /// Fused entries by node, changed by the test between batches (an add-on's facts arriving).
    struct PerNode(std::cell::RefCell<HashMap<SrcNodeId, Arc<SemEntry>>>);

    impl SemLookup for PerNode {
        fn sem(&self, id: SrcNodeId) -> Option<Arc<SemEntry>> {
            self.0.borrow().get(&id).cloned()
        }
    }

    fn entry_level(role: gorca_model::sem::SemRole, level: u8) -> Arc<SemEntry> {
        let mut e = SemEntry::default();
        e.sem.role = role;
        e.sem.level = level;
        Arc::new(e)
    }

    /// A document whose source roles are all plain, and whose headings, landmarks, list and list
    /// items come only from facts applied after the load (a plugin's refinement): the browse
    /// categories (H, D, L, I) find them in both directions, and follow a later patch.
    #[test]
    fn roles_that_arrive_as_facts_after_the_load_reach_the_quick_nav_categories() {
        use gorca_doc::web::Cat;
        use gorca_model::sem::SemRole;
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        let facts = PerNode(std::cell::RefCell::new(HashMap::new()));
        // body(1) -> [a(2), b(3), list(4) -> [i(5), i(6)], c(7), d(8)], all plain paragraphs.
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                n(1, Role::DocumentWeb),
                n(2, Role::Paragraph),
                n(3, Role::Paragraph),
                n(4, Role::Paragraph),
                n(5, Role::Paragraph),
                n(6, Role::Paragraph),
                n(7, Role::Paragraph),
                n(8, Role::Paragraph),
            ]),
            list(1, &[2, 3, 4, 7, 8]),
            list(4, &[5, 6]),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, batch, &facts, &[]).unwrap();
        let ids: Vec<DocNodeId> = (2..=8).map(|n| t.id_of(SrcNodeId(n)).unwrap()).collect();
        let (h2, nav, lst, i5, i6, h7, h8) =
            (ids[0], ids[1], ids[2], ids[3], ids[4], ids[5], ids[6]);
        for c in [Cat::HEADING, Cat::ANY_LANDMARK, Cat::LIST, Cat::LIST_ITEM] {
            assert!(
                w.doc().first_of(c).is_none(),
                "nothing before the facts: {c:?}"
            );
        }

        // The facts arrive: no upsert, only changed entries (what a plugin's reply does).
        {
            let mut m = facts.0.borrow_mut();
            m.insert(SrcNodeId(2), entry_level(SemRole::Heading, 1));
            m.insert(SrcNodeId(3), entry_level(SemRole::Navigation, 0));
            m.insert(SrcNodeId(4), entry_level(SemRole::List, 0));
            m.insert(SrcNodeId(5), entry_level(SemRole::ListItem, 0));
            m.insert(SrcNodeId(6), entry_level(SemRole::ListItem, 0));
            m.insert(SrcNodeId(7), entry_level(SemRole::Heading, 2));
        }
        let changed: Vec<SrcNodeId> = (2..=7).map(SrcNodeId).collect();
        t.apply_fused(&mut w, vec![], &facts, &changed).unwrap();
        let d = w.doc();
        // H, forward and backward, with the level.
        assert_eq!(d.first_of(Cat::HEADING), Some(h2));
        assert_eq!(d.next(h2, Cat::HEADING), Some(h7));
        assert_eq!(d.next(h7, Cat::HEADING), None);
        assert_eq!(d.prev(h7, Cat::HEADING), Some(h2));
        assert_eq!(d.prev(h2, Cat::HEADING), None);
        assert_eq!(d.next(h2, Cat::HEADING_2), Some(h7));
        assert_eq!(d.next(h2, Cat::HEADING_1), None);
        // D.
        assert_eq!(d.first_of(Cat::ANY_LANDMARK), Some(nav));
        assert_eq!(d.next(h2, Cat::ANY_LANDMARK), Some(nav));
        assert_eq!(d.prev(h7, Cat::ANY_LANDMARK), Some(nav));
        assert_eq!(d.next(nav, Cat::ANY_LANDMARK), None);
        // L and I.
        assert_eq!(d.next(nav, Cat::LIST), Some(lst));
        assert_eq!(d.prev(h7, Cat::LIST), Some(lst));
        assert_eq!(d.next(lst, Cat::LIST_ITEM), Some(i5));
        assert_eq!(d.next(i5, Cat::LIST_ITEM), Some(i6));
        assert_eq!(d.prev(h7, Cat::LIST_ITEM), Some(i6));
        assert_eq!(d.prev(i6, Cat::LIST_ITEM), Some(i5));
        assert_eq!(d.prev(i5, Cat::LIST_ITEM), None);
        // The node's own role and level are the fused ones.
        assert_eq!(d.node(h2).unwrap().role, SemRole::Heading);
        assert_eq!(d.node(h2).unwrap().level, 1);
        assert_eq!(d.node(h7).unwrap().level, 2);

        // A later patch: the first heading becomes level 3, the landmark goes away, a fourth
        // plain paragraph becomes a heading.
        {
            let mut m = facts.0.borrow_mut();
            m.insert(SrcNodeId(2), entry_level(SemRole::Heading, 3));
            m.insert(SrcNodeId(3), entry_level(SemRole::Generic, 0));
            m.insert(SrcNodeId(8), entry_level(SemRole::Heading, 1));
        }
        t.apply_fused(
            &mut w,
            vec![],
            &facts,
            &[SrcNodeId(2), SrcNodeId(3), SrcNodeId(8)],
        )
        .unwrap();
        let d = w.doc();
        assert_eq!(d.node(h2).unwrap().level, 3);
        assert_eq!(d.first_of(Cat::HEADING_3), Some(h2));
        assert!(
            d.first_of(Cat::ANY_LANDMARK).is_none(),
            "the landmark is gone"
        );
        assert_eq!(d.next(h7, Cat::HEADING), Some(h8));
        assert_eq!(d.prev(h8, Cat::HEADING), Some(h7));
        assert_eq!(d.next(h2, Cat::HEADING_1), Some(h8));
        assert_eq!(d.first_of(Cat::HEADING_1), Some(h8));
    }

    // ---- review probes (2026-10-27 browse name-only / fused names) ----------------------------

    fn review_build(t: &mut Translator, w: &mut gorca_doc::web::DocWriter, batch: Vec<DocDelta>) {
        t.apply(w, batch).unwrap();
        w.publish();
    }

    /// RV-2: text that arrives later on a node deeper than the 4-ancestor marker walk under a
    /// named, empty dialog leaves the dialog's U+FFFC anchor behind.
    #[test]
    fn review_probe_deep_content_removes_the_name_only_anchor() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut leaf = n(8, Role::StaticText);
        leaf.local = None;
        review_build(
            &mut t,
            &mut w,
            vec![
                DocDelta::Reset {
                    root: SrcNodeId(1),
                    nav_id: 1,
                },
                DocDelta::Upsert(vec![
                    n(1, Role::DocumentWeb),
                    with_display(named(n(2, Role::Dialog), "Settings"), "block"),
                    with_display(n(3, Role::Panel), "block"),
                    with_display(n(4, Role::Panel), "block"),
                    with_display(n(5, Role::Panel), "block"),
                    with_display(n(6, Role::Panel), "block"),
                    with_display(n(7, Role::Panel), "block"),
                    leaf,
                ]),
                list(1, &[2]),
                list(2, &[3]),
                list(3, &[4]),
                list(4, &[5]),
                list(5, &[6]),
                list(6, &[7]),
                list(7, &[8]),
                DocDelta::Settled { batch: 1 },
            ],
        );
        r.with(|d| assert!(d.text_in(0, d.text_len()).contains("\u{FFFC}")));
        // The body text renders later, five wrappers deep.
        review_build(
            &mut t,
            &mut w,
            vec![
                DocDelta::Upsert(vec![txt(8, "Dark theme")]),
                DocDelta::Settled { batch: 2 },
            ],
        );
        r.with(|d| {
            let text = d.text_in(0, d.text_len());
            assert!(text.contains("Dark theme"), "{text:?}");
            assert!(!text.contains("\u{FFFC}"), "stale anchor: {text:?}");
        });
    }

    /// RV-3: a name that goes away leaves its anchor (disclosed by the implementer).
    #[test]
    fn review_probe_cleared_name_removes_the_anchor() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        review_build(
            &mut t,
            &mut w,
            vec![
                DocDelta::Reset {
                    root: SrcNodeId(1),
                    nav_id: 1,
                },
                DocDelta::Upsert(vec![
                    n(1, Role::DocumentWeb),
                    with_display(named(n(2, Role::ListItem), "Alice"), "block"),
                ]),
                list(1, &[2]),
                DocDelta::Settled { batch: 1 },
            ],
        );
        review_build(
            &mut t,
            &mut w,
            vec![
                DocDelta::Upsert(vec![with_display(n(2, Role::ListItem), "block")]),
                DocDelta::Settled { batch: 2 },
            ],
        );
        r.with(|d| {
            let text = d.text_in(0, d.text_len());
            assert!(!text.contains("\u{FFFC}"), "stale anchor: {text:?}");
        });
    }

    /// RV-1: the options of a collapsed Firefox `<select>` (combo box > menu > menu item, named,
    /// no text) get anchors and become browse lines; NVDA never renders combo box children
    /// (gecko_ia2.cpp renderChildren = false for ROLE_SYSTEM_COMBOBOX).
    #[test]
    fn review_probe_collapsed_select_options_get_no_anchor() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut cb = with_display(named(n(2, Role::ComboBox), "Country"), "inline-block");
        cb.text = None;
        review_build(
            &mut t,
            &mut w,
            vec![
                DocDelta::Reset {
                    root: SrcNodeId(1),
                    nav_id: 1,
                },
                DocDelta::Upsert(vec![
                    n(1, Role::DocumentWeb),
                    cb,
                    n(3, Role::Menu),
                    named(n(4, Role::MenuItem), "Germany"),
                    named(n(5, Role::MenuItem), "France"),
                ]),
                list(1, &[2]),
                list(2, &[3]),
                list(3, &[4, 5]),
                DocDelta::Settled { batch: 1 },
            ],
        );
        r.with(|d| {
            let opts: Vec<_> = d
                .preorder()
                .filter_map(|id| d.node(id))
                .filter(|v| v.role == SemRole::MenuItem)
                .map(|v| v.text.map(str::to_owned))
                .collect();
            assert!(opts.iter().all(Option::is_none), "option anchors: {opts:?}");
        });
    }

    /// RV-7 (timing, not a gate): a chat of N aria-label-only messages, built in one batch.
    #[test]
    #[ignore = "review timing probe"]
    fn review_probe_many_name_only_items_build_cost() {
        // The same N list items: named and empty (anchored), unnamed and empty, and each with a
        // real text child (what a page with content costs).
        for (label, mode) in [
            ("named-empty", 1u8),
            ("unnamed-empty", 0),
            ("text-child", 2),
        ] {
            for count in [2_000u64, 10_000, 40_000] {
                let (mut w, _r) = channel(1);
                let mut t = Translator::new();
                let mut nodes = vec![
                    n(1, Role::DocumentWeb),
                    with_display(n(2, Role::List), "block"),
                ];
                let kids: Vec<u64> = (0..count).map(|i| 10 + i * 2).collect();
                let mut lists = Vec::new();
                for &k in &kids {
                    let li = with_display(n(k, Role::ListItem), "block");
                    nodes.push(if mode == 1 {
                        named(li, "Alice, 10:42, hello there")
                    } else {
                        li
                    });
                    if mode == 2 {
                        nodes.push(txt(k + 1, "Alice, 10:42, hello there"));
                        lists.push(list(k, &[k + 1]));
                    }
                }
                let mut batch = vec![
                    DocDelta::Reset {
                        root: SrcNodeId(1),
                        nav_id: 1,
                    },
                    DocDelta::Upsert(nodes),
                    list(1, &[2]),
                    list(2, &kids),
                ];
                batch.extend(lists);
                batch.push(DocDelta::Settled { batch: 1 });
                let t0 = std::time::Instant::now();
                review_build(&mut t, &mut w, batch);
                eprintln!("REVIEW build {label} {count}: {:?}", t0.elapsed());
            }
        }
    }
    // ---- RL-3 churn attribution (ADR-0030 LP-c) -------------------------------------------

    fn churn_base3() -> Vec<DocDelta> {
        vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                with_display(n(2, Role::List), "block"),
                with_display(n(3, Role::ListItem), "block"),
                txt(4, "a"),
                with_display(n(5, Role::ListItem), "block"),
                txt(6, "b"),
                with_display(n(7, Role::ListItem), "block"),
                txt(8, "c"),
                // A sibling outside the list, for the focus-attribution control.
                with_display(n(9, Role::Paragraph), "block"),
            ]),
            list(1, &[2, 9]),
            list(2, &[3, 5, 7]),
            list(3, &[4]),
            list(5, &[6]),
            list(7, &[8]),
            DocDelta::Settled { batch: 1 },
        ]
    }

    fn churn_append(id: u64, text: &str, kids: &[u64]) -> Vec<DocDelta> {
        vec![
            DocDelta::Upsert(vec![
                with_display(n(id, Role::ListItem), "block"),
                txt(id + 1, text),
            ]),
            list(2, kids),
            list(id, &[id + 1]),
            DocDelta::Settled { batch: 2 },
        ]
    }

    fn extent_suspect(w: &mut DocWriter, id: DocNodeId) -> bool {
        w.doc()
            .node(id)
            .and_then(|v| v.data)
            .and_then(|m| m.extent.as_deref())
            .is_some_and(|e| e.suspect)
    }

    #[test]
    fn a_scroll_attributed_end_churn_marks_the_list_suspect() {
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, churn_base3()).unwrap();
        let list_id = t.id_of(SrcNodeId(2)).unwrap();
        assert!(!extent_suspect(&mut w, list_id));
        t.set_churn_gate(true, None);
        t.apply(&mut w, churn_append(10, "d", &[3, 5, 7, 10]))
            .unwrap();
        assert!(
            extent_suspect(&mut w, list_id),
            "an appended member within a scroll window marks the list suspect"
        );
    }

    #[test]
    fn a_churn_without_a_scroll_or_focus_move_is_not_suspect() {
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, churn_base3()).unwrap();
        let list_id = t.id_of(SrcNodeId(2)).unwrap();
        t.apply(&mut w, churn_append(10, "d", &[3, 5, 7, 10]))
            .unwrap();
        assert!(
            !extent_suspect(&mut w, list_id),
            "an idle append is a static edit, not a virtual-list slide"
        );
    }

    #[test]
    fn a_focus_move_inside_the_list_attributes_churn_but_outside_does_not() {
        // Focus outside the list (its sibling paragraph): not attributed.
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, churn_base3()).unwrap();
        let list_id = t.id_of(SrcNodeId(2)).unwrap();
        let outside = t.id_of(SrcNodeId(9)).unwrap();
        t.set_churn_gate(false, Some(outside));
        t.apply(&mut w, churn_append(10, "d", &[3, 5, 7, 10]))
            .unwrap();
        assert!(!extent_suspect(&mut w, list_id));

        // Focus on an item inside the list: attributed.
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, churn_base3()).unwrap();
        let list_id = t.id_of(SrcNodeId(2)).unwrap();
        let inside = t.id_of(SrcNodeId(3)).unwrap();
        t.set_churn_gate(false, Some(inside));
        t.apply(&mut w, churn_append(10, "d", &[3, 5, 7, 10]))
            .unwrap();
        assert!(extent_suspect(&mut w, list_id));
    }

    #[test]
    fn a_middle_membership_change_is_not_end_churn() {
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, churn_base3()).unwrap();
        let list_id = t.id_of(SrcNodeId(2)).unwrap();
        t.set_churn_gate(true, None);
        t.apply(
            &mut w,
            vec![
                list(2, &[3, 7]),
                DocDelta::Removed(vec![SrcNodeId(5), SrcNodeId(6)]),
                DocDelta::Settled { batch: 2 },
            ],
        )
        .unwrap();
        assert!(
            !extent_suspect(&mut w, list_id),
            "only a change of the first or last member is end-of-list churn"
        );
    }

    #[test]
    fn a_window_slide_replaces_both_ends_and_marks_the_list_suspect() {
        let (mut w, _r) = channel(1);
        let mut t = Translator::new();
        t.apply(&mut w, churn_base3()).unwrap();
        let list_id = t.id_of(SrcNodeId(2)).unwrap();
        t.set_churn_gate(true, None);
        t.apply(
            &mut w,
            vec![
                DocDelta::Upsert(vec![
                    with_display(n(20, Role::ListItem), "block"),
                    txt(21, "x"),
                    with_display(n(22, Role::ListItem), "block"),
                    txt(23, "y"),
                ]),
                list(2, &[20, 22]),
                list(20, &[21]),
                list(22, &[23]),
                DocDelta::Removed(vec![
                    SrcNodeId(3),
                    SrcNodeId(4),
                    SrcNodeId(5),
                    SrcNodeId(6),
                    SrcNodeId(7),
                    SrcNodeId(8),
                ]),
                DocDelta::Settled { batch: 2 },
            ],
        )
        .unwrap();
        assert!(
            extent_suspect(&mut w, list_id),
            "a virtual window slide changes the ends even when the count stays"
        );
    }

    // ---- synthetic containers and buttons (ADR-0029) --------------------------------------

    use gorca_model::synth::{SynthKey, SynthKind, SynthPlan, SynthRole};

    #[derive(Default)]
    struct SynthSem {
        plans: HashMap<SrcNodeId, Vec<SynthPlan>>,
        entries: HashMap<SrcNodeId, Arc<SemEntry>>,
        vacts: HashMap<SrcNodeId, Arc<gorca_model::VActs>>,
        limit: std::cell::Cell<u64>,
    }

    impl SemLookup for SynthSem {
        fn sem(&self, src: SrcNodeId) -> Option<Arc<SemEntry>> {
            self.entries.get(&src).cloned()
        }
        fn has_structure(&self) -> bool {
            !self.plans.is_empty()
        }
        fn groups(&self, src: SrcNodeId) -> Vec<SynthPlan> {
            self.plans.get(&src).cloned().unwrap_or_default()
        }
        fn structure_parents(&self) -> Vec<SrcNodeId> {
            self.plans.keys().copied().collect()
        }
        fn has_vacts(&self) -> bool {
            !self.vacts.is_empty()
        }
        fn vacts(&self, src: SrcNodeId) -> Option<Arc<gorca_model::VActs>> {
            self.vacts.get(&src).cloned()
        }
        fn note_structure_limit(&self, count: u64) {
            self.limit.set(self.limit.get().saturating_add(count));
        }
    }

    fn synth_plan(key: u16, role: SynthRole, name: &str, members: &[u64]) -> SynthPlan {
        SynthPlan {
            key: SynthKey::new("p", 7, key),
            role,
            name: Arc::from(name),
            plugin: Arc::from("p"),
            owner: Arc::from("Addon"),
            tainted: false,
            members: members.iter().map(|m| SrcNodeId(*m)).collect(),
        }
    }

    fn synth_batch() -> Vec<DocDelta> {
        vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                with_display(n(2, Role::Paragraph), "block"),
                with_display(n(3, Role::Paragraph), "block"),
                with_display(n(4, Role::Paragraph), "block"),
            ]),
            list(1, &[2, 3, 4]),
            DocDelta::Settled { batch: 1 },
        ]
    }

    /// A declared container is inserted as an ordinary node of its role: members keep their
    /// ids, the quick-nav categories find it in the same publish, re-anchoring keeps its id,
    /// and dissolving hoists the members back in place.
    #[test]
    fn a_synthetic_container_builds_reresolves_and_dissolves_keeping_ids() {
        use gorca_doc::web::Cat;
        use gorca_model::sem::SemRole;
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        sem.plans.insert(
            SrcNodeId(1),
            vec![synth_plan(1, SynthRole::Region, "Chat header", &[2, 3])],
        );
        t.apply_fused(&mut w, synth_batch(), &sem, &[]).unwrap();
        w.publish();
        let (id2, id3, id4) = (
            t.id_of(SrcNodeId(2)).unwrap(),
            t.id_of(SrcNodeId(3)).unwrap(),
            t.id_of(SrcNodeId(4)).unwrap(),
        );
        let mut cid = None;
        r.with(|d| {
            let kids: Vec<DocNodeId> = d
                .children(t.id_of(SrcNodeId(1)).unwrap())
                .collect::<Vec<_>>();
            let c = kids
                .into_iter()
                .find(|n| d.synth_nodes() == 1 && d.node(*n).and_then(|v| v.synth()).is_some())
                .unwrap();
            cid = Some(c);
            let v = d.node(c).unwrap();
            assert_eq!(v.role, SemRole::Region);
            assert_eq!(v.name, Some("Chat header"));
            let info = v.synth().unwrap();
            assert_eq!(
                info.kind,
                SynthKind::Container {
                    role: SynthRole::Region
                }
            );
            assert!(!info.tainted);
            assert!(v.flags.contains(NodeFlags::REGION));
            assert_eq!(d.parent(id2), Some(c));
            assert_eq!(d.parent(id3), Some(c));
            assert_eq!(d.children(c).collect::<Vec<_>>(), vec![id2, id3]);
            assert_eq!(d.synth_nodes(), 1);
            assert_eq!(d.first_of(Cat::ANY_LANDMARK), Some(c));
            assert_eq!(d.first_of(Cat::REGION), Some(c));
            assert_eq!(d.first_of(Cat::LANDMARK), None);
            let root_kids: Vec<DocNodeId> = d.children(t.id_of(SrcNodeId(1)).unwrap()).collect();
            assert_eq!(
                root_kids,
                vec![c, id4],
                "the run is replaced by the container"
            );
        });
        let c = cid.unwrap();

        // A re-render adds a sibling after the run: the container keeps its id, the members
        // theirs, and the new sibling stays outside.
        let mut batch = vec![
            DocDelta::Upsert(vec![with_display(n(5, Role::Paragraph), "block")]),
            list(1, &[2, 3, 5, 4]),
            DocDelta::Settled { batch: 2 },
        ];
        t.apply_fused(&mut w, std::mem::take(&mut batch), &sem, &[])
            .unwrap();
        w.publish();
        let id5 = t.id_of(SrcNodeId(5)).unwrap();
        assert_eq!(t.id_of(SrcNodeId(2)), Some(id2));
        assert_eq!(t.id_of(SrcNodeId(3)), Some(id3));
        r.with(|d| {
            let container = d
                .children(t.id_of(SrcNodeId(1)).unwrap())
                .find(|n| d.node(*n).and_then(|v| v.synth()).is_some())
                .unwrap();
            assert_eq!(container, c, "the container id is stable");
            assert_eq!(d.children(c).collect::<Vec<_>>(), vec![id2, id3]);
            let root_kids: Vec<DocNodeId> = d.children(t.id_of(SrcNodeId(1)).unwrap()).collect();
            assert_eq!(root_kids, vec![c, id5, id4]);
        });

        // The declaration goes away: the container dissolves, the members return to the parent
        // at its place with their ids intact, and the quick-nav entry is gone.
        t.apply_fused(&mut w, vec![], &SynthSem::default(), &[])
            .unwrap();
        w.publish();
        r.with(|d| {
            assert_eq!(d.synth_nodes(), 0);
            assert!(!d.is_attached(c) && !d.contains(c));
            let root_kids: Vec<DocNodeId> = d.children(t.id_of(SrcNodeId(1)).unwrap()).collect();
            assert_eq!(root_kids, vec![id2, id3, id5, id4]);
            assert_eq!(d.first_of(Cat::ANY_LANDMARK), None);
        });
    }

    /// A `list` container is built only when every member is already a list item; nested
    /// containers stay proper (outer -> inner -> members, outer -> remaining sibling).
    #[test]
    fn a_synthetic_list_needs_list_item_members_and_containers_nest() {
        use gorca_doc::web::Cat;
        use gorca_model::sem::SemRole;
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        sem.plans.insert(
            SrcNodeId(1),
            vec![synth_plan(1, SynthRole::List, "Unread", &[2, 3])],
        );
        t.apply_fused(&mut w, synth_batch(), &sem, &[]).unwrap();
        w.publish();
        let (id2, id3) = (
            t.id_of(SrcNodeId(2)).unwrap(),
            t.id_of(SrcNodeId(3)).unwrap(),
        );
        r.with(|d| {
            assert_eq!(d.synth_nodes(), 0, "plain paragraphs are no list items");
            assert_eq!(d.children(id2).count(), 0);
            assert_eq!(d.first_of(Cat::LIST), None);
        });

        let mut sem = SynthSem::default();
        sem.entries
            .insert(SrcNodeId(2), entry_with(SemRole::ListItem));
        sem.entries
            .insert(SrcNodeId(3), entry_with(SemRole::ListItem));
        sem.plans.insert(
            SrcNodeId(1),
            vec![
                synth_plan(1, SynthRole::List, "Unread", &[2, 3]),
                synth_plan(2, SynthRole::Group, "Pair", &[2, 3]),
            ],
        );
        t.apply_fused(&mut w, vec![], &sem, &[SrcNodeId(2), SrcNodeId(3)])
            .unwrap();
        w.publish();
        r.with(|d| {
            let root = t.id_of(SrcNodeId(1)).unwrap();
            let outer = d
                .children(root)
                .find(|n| d.node(*n).and_then(|v| v.synth()).is_some())
                .expect("list container");
            assert_eq!(d.node(outer).unwrap().role, SemRole::List);
            assert_eq!(d.first_of(Cat::LIST), Some(outer));
            let kids: Vec<DocNodeId> = d.children(outer).collect();
            // Identical spans are refused as overlap upstream; here equal plans are checked
            // by the bridge, and the writer keeps only one level of them. An inner run must be
            // strictly inside: use [2,3] inside [2,3,4] in the next batch.
            assert!(kids.contains(&id2) || kids.contains(&id3));
        });

        // Strict nesting: outer [2, 3, 4], inner [2, 3].
        let mut sem = SynthSem::default();
        sem.plans.insert(
            SrcNodeId(1),
            vec![
                synth_plan(3, SynthRole::Group, "Outer", &[2, 3, 4]),
                synth_plan(4, SynthRole::Group, "Inner", &[2, 3]),
            ],
        );
        t.apply_fused(&mut w, vec![], &sem, &[]).unwrap();
        w.publish();
        let id4 = t.id_of(SrcNodeId(4)).unwrap();
        r.with(|d| {
            let root = t.id_of(SrcNodeId(1)).unwrap();
            let outer = d
                .children(root)
                .find(|n| d.node(*n).and_then(|v| v.synth()).is_some())
                .expect("outer container");
            assert_eq!(d.node(outer).unwrap().name, Some("Outer"));
            let outer_kids: Vec<DocNodeId> = d.children(outer).collect();
            assert_eq!(outer_kids.len(), 2);
            let inner = outer_kids[0];
            assert_eq!(d.node(inner).unwrap().name, Some("Inner"));
            assert_eq!(d.children(inner).collect::<Vec<_>>(), vec![id2, id3]);
            assert_eq!(outer_kids[1], id4);
            assert_eq!(d.synth_nodes(), 2);
        });
    }

    /// SF-5: the 64-container per-owner bound is per scope across every parent. Forty plans on
    /// each of two parents from one owner build 64 in total; the sixteen over the bound are
    /// refused and counted as `Limit`.
    #[test]
    fn the_sixty_four_container_owner_bound_spans_every_parent() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        let kids_a: Vec<u64> = (100..180).collect();
        let kids_b: Vec<u64> = (200..280).collect();
        for (i, pair) in kids_a.as_chunks::<2>().0.iter().enumerate() {
            sem.plans.entry(SrcNodeId(2)).or_default().push(synth_plan(
                u16::try_from(i + 1).unwrap(),
                SynthRole::Group,
                "g",
                pair,
            ));
        }
        for (i, pair) in kids_b.as_chunks::<2>().0.iter().enumerate() {
            sem.plans.entry(SrcNodeId(3)).or_default().push(synth_plan(
                u16::try_from(i + 41).unwrap(),
                SynthRole::Group,
                "g",
                pair,
            ));
        }
        let mut ups = vec![
            with_display(n(1, Role::DocumentWeb), "block"),
            with_display(n(2, Role::Paragraph), "block"),
            with_display(n(3, Role::Paragraph), "block"),
        ];
        for id in kids_a.iter().chain(&kids_b) {
            ups.push(with_display(n(*id, Role::Paragraph), "block"));
        }
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(ups),
            list(1, &[2, 3]),
            list(2, &kids_a),
            list(3, &kids_b),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, batch, &sem, &[]).unwrap();
        w.publish();
        assert_eq!(sem.limit.get(), 16, "sixteen declarations over the bound");
        assert_eq!(t.stats().structure_limit, 16);
        r.with(|d| {
            let id2 = t.id_of(SrcNodeId(2)).unwrap();
            let id3 = t.id_of(SrcNodeId(3)).unwrap();
            let containers = |id: DocNodeId| {
                d.children(id)
                    .filter(|n| d.node(*n).and_then(|v| v.synth()).is_some())
                    .count()
            };
            assert_eq!(containers(id2) + containers(id3), 64);
            assert_eq!(containers(id2), 40, "the first parent keeps its plans");
            assert_eq!(
                containers(id3),
                24,
                "the rest use the remaining owner slots"
            );
            assert_eq!(d.synth_nodes(), 64);
        });
    }

    /// SF-5: synthetic nesting depth counts total synthetic ancestry, including containers
    /// declared on ancestor observed parents, not only siblings on one parent.
    #[test]
    fn synthetic_depth_counts_ancestor_containers_across_observed_parents() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        // root(1) -> parent2 [node3 -> parent3 [6,7], node5]
        // parent3's 6 -> [8, 9] (observed parent 6)
        sem.plans.insert(
            SrcNodeId(2),
            vec![synth_plan(1, SynthRole::Group, "outer", &[3, 5])],
        );
        sem.plans.insert(
            SrcNodeId(3),
            vec![synth_plan(2, SynthRole::Group, "middle", &[6, 7])],
        );
        sem.plans.insert(
            SrcNodeId(6),
            vec![synth_plan(3, SynthRole::Group, "deep", &[8, 9])],
        );
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                with_display(n(2, Role::Paragraph), "block"),
                with_display(n(3, Role::Paragraph), "block"),
                with_display(n(5, Role::Paragraph), "block"),
                with_display(n(6, Role::Paragraph), "block"),
                with_display(n(7, Role::Paragraph), "block"),
                with_display(n(8, Role::Paragraph), "block"),
                with_display(n(9, Role::Paragraph), "block"),
            ]),
            list(1, &[2]),
            list(2, &[3, 5]),
            list(3, &[6, 7]),
            list(6, &[8, 9]),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, batch, &sem, &[]).unwrap();
        w.publish();
        r.with(|d| {
            let id3 = t.id_of(SrcNodeId(3)).unwrap();
            let id6 = t.id_of(SrcNodeId(6)).unwrap();
            let outer = d.parent(id3).expect("outer wraps node3");
            assert_eq!(d.node(outer).unwrap().name, Some("outer"));
            assert!(d.node(outer).unwrap().synth().is_some());
            let middle = d.parent(id6).expect("middle wraps node6");
            assert_eq!(d.node(middle).unwrap().name, Some("middle"));
            assert!(d.node(middle).unwrap().synth().is_some());
            let deep = d
                .children(id6)
                .find(|n| d.node(*n).and_then(|v| v.synth()).is_some());
            assert_eq!(deep, None, "depth 3 is refused across observed parents");
            assert_eq!(d.synth_nodes(), 2);
        });
        assert_eq!(t.stats().structure_limit, 1, "the depth refusal is counted");
    }

    /// A first-party `show = button` offer becomes a synthetic leaf right after its host; a
    /// withdrawal removes it again.
    #[test]
    fn a_first_party_virtual_button_follows_its_host_and_leaves_with_the_offer() {
        use gorca_model::sem::SemRole;
        use gorca_model::{ShowAs, VActKind, VActOwner, VActStep, VActTarget, VAction, VActs};
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        let owner = VActOwner {
            id: Arc::from("p"),
            name: Arc::from("P"),
            first_party: true,
            tainted: false,
        };
        sem.vacts.insert(
            SrcNodeId(2),
            Arc::new(VActs {
                actions: vec![VAction {
                    owner,
                    id: 1,
                    label: Arc::from("Reply"),
                    kind: VActKind::Reply,
                    primary: false,
                    show: ShowAs::Button,
                    steps: smallvec::smallvec![VActStep::Focus(VActTarget::Host)],
                    basis: 1,
                }],
                selectors: Vec::new(),
            }),
        );
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                with_display(n(2, Role::Button), "block"),
                with_display(n(3, Role::Paragraph), "block"),
            ]),
            list(1, &[2, 3]),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, batch, &sem, &[]).unwrap();
        w.publish();
        let (id2, id3) = (
            t.id_of(SrcNodeId(2)).unwrap(),
            t.id_of(SrcNodeId(3)).unwrap(),
        );
        let mut sid = None;
        r.with(|d| {
            let root = t.id_of(SrcNodeId(1)).unwrap();
            let kids: Vec<DocNodeId> = d.children(root).collect();
            assert_eq!(kids.len(), 3);
            assert_eq!(kids[0], id2);
            assert_eq!(kids[2], id3);
            let b = kids[1];
            sid = Some(b);
            let v = d.node(b).unwrap();
            assert_eq!(v.role, SemRole::Button);
            assert_eq!(v.name, Some("Reply"));
            let info = v.synth().unwrap();
            assert_eq!(
                info.kind,
                SynthKind::Button {
                    host: id2,
                    action: 1
                }
            );
            assert!(!info.tainted);
            assert_eq!(d.synth_nodes(), 1);
        });
        let s = sid.unwrap();
        // The offer is withdrawn (a changed entry): the button leaves.
        t.apply_fused(&mut w, vec![], &SynthSem::default(), &[SrcNodeId(2)])
            .unwrap();
        w.publish();
        r.with(|d| {
            assert_eq!(d.synth_nodes(), 0);
            assert!(!d.is_attached(s) && !d.contains(s));
            let root = t.id_of(SrcNodeId(1)).unwrap();
            assert_eq!(d.children(root).collect::<Vec<_>>(), vec![id2, id3]);
        });
    }

    /// A host's `Sub` target may arrive in a later batch than the host itself (the observation
    /// mirror and the fused facts are asynchronous): the host must re-resolve its virtual
    /// actions when a descendant changes, or the action is lost until the host is updated again.
    #[test]
    fn vacts_reresolve_on_a_host_when_a_descendant_arrives_later() {
        use gorca_model::{ShowAs, VActKind, VActOwner, VActStep, VActTarget, VAction, VActs};
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let owner = VActOwner {
            id: Arc::from("p"),
            name: Arc::from("P"),
            first_party: true,
            tainted: false,
        };
        let make = |target: u64| VActs {
            actions: vec![VAction {
                owner: owner.clone(),
                id: 1,
                label: Arc::from("Menu"),
                kind: VActKind::OpenMenu,
                primary: true,
                show: ShowAs::Attached,
                steps: smallvec::smallvec![VActStep::Focus(VActTarget::Sub(target))],
                basis: 1,
            }],
            selectors: Vec::new(),
        };
        // Batch 1: the host is mirrored, its target is not there yet.
        let first = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                with_display(n(2, Role::Paragraph), "block"),
            ]),
            list(1, &[2]),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, first, &SynthSem::default(), &[])
            .unwrap();
        w.publish();
        let host = t.id_of(SrcNodeId(2)).unwrap();
        r.with(|d| assert!(d.node(host).unwrap().data.is_none_or(|m| m.vacts.is_none())));

        // Batch 2: only the descendant arrives; the host itself did not change.
        let mut sem = SynthSem::default();
        sem.vacts.insert(SrcNodeId(2), Arc::new(make(3)));
        let second = vec![
            DocDelta::Upsert(vec![with_display(n(3, Role::Paragraph), "block")]),
            list(2, &[3]),
            DocDelta::Settled { batch: 2 },
        ];
        t.apply_fused(&mut w, second, &sem, &[SrcNodeId(3)])
            .unwrap();
        w.publish();
        let target = t.id_of(SrcNodeId(3)).unwrap();
        r.with(|d| {
            let acts = d
                .node(host)
                .unwrap()
                .data
                .and_then(|m| m.vacts.clone())
                .expect("host vacts resolved after target arrival");
            assert_eq!(acts.actions.len(), 1);
            let VActStep::Focus(VActTarget::Sub(n)) = &acts.actions[0].steps[0] else {
                panic!("unexpected step {:?}", acts.actions[0].steps[0]);
            };
            assert_eq!(*n, target.to_u64());
        });
    }

    /// A `Sub` target that resolves to a RunLayer text run (no transport key) must be dropped,
    /// not bound to a node that a pointer step cannot locate.
    #[test]
    fn vacts_drop_a_sub_target_on_a_run_leaf() {
        use gorca_model::{ShowAs, VActKind, VActOwner, VActStep, VActTarget, VAction, VActs};
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let owner = VActOwner {
            id: Arc::from("p"),
            name: Arc::from("P"),
            first_party: true,
            tainted: false,
        };
        let mut sem = SynthSem::default();
        sem.vacts.insert(
            SrcNodeId(2),
            Arc::new(VActs {
                actions: vec![VAction {
                    owner,
                    id: 1,
                    label: Arc::from("Menu"),
                    kind: VActKind::OpenMenu,
                    primary: true,
                    show: ShowAs::Attached,
                    steps: smallvec::smallvec![VActStep::Pointer(gorca_model::VActPointer {
                        target: VActTarget::Sub(3),
                        button: gorca_model::VActButton::Left,
                        clicks: 1,
                        aim: gorca_model::VActAim::Centre,
                    })],
                    basis: 1,
                }],
                selectors: Vec::new(),
            }),
        );
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                with_display(n(2, Role::Panel), "block"),
                txt(3, "run text"),
            ]),
            list(1, &[2]),
            list(2, &[3]),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, batch, &sem, &[]).unwrap();
        w.publish();
        let host = t.id_of(SrcNodeId(2)).unwrap();
        r.with(|d| {
            assert!(
                d.node(host).unwrap().data.is_none_or(|m| m.vacts.is_none()),
                "the run target must be dropped"
            );
        });
    }

    fn show_button_offer(label: &str) -> Arc<gorca_model::VActs> {
        use gorca_model::{ShowAs, VActKind, VActOwner, VActStep, VActTarget, VAction, VActs};
        Arc::new(VActs {
            actions: vec![VAction {
                owner: VActOwner {
                    id: Arc::from("p"),
                    name: Arc::from("P"),
                    first_party: true,
                    tainted: false,
                },
                id: 1,
                label: Arc::from(label),
                kind: VActKind::OpenMenu,
                primary: false,
                show: ShowAs::Button,
                steps: smallvec::smallvec![VActStep::Cursor(VActTarget::Host)],
                basis: 1,
            }],
            selectors: Vec::new(),
        })
    }

    /// Telegram-shaped group: two messages in one observed parent, each with RunLayer leaves
    /// and nested content (a quote and inline keyboard controls). Each synthetic message-menu
    /// button follows its own complete host subtree, never a sibling or a group boundary.
    #[test]
    fn synthetic_buttons_follow_each_host_in_a_multi_message_group() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        sem.vacts
            .insert(SrcNodeId(3), show_button_offer("Message menu 1"));
        sem.vacts
            .insert(SrcNodeId(8), show_button_offer("Message menu 2"));
        let mut quote = with_display(n(5, Role::Panel), "block");
        quote.name = Some(Arc::from("Reply quote"));
        let mut inline = with_display(n(11, Role::Button), "inline-block");
        inline.name = Some(Arc::from("Open link"));
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                with_display(n(2, Role::Panel), "block"),
                with_display(n(3, Role::Panel), "block"),
                txt(4, "first message text"),
                quote,
                txt(6, "quoted text"),
                txt(7, "tail"),
                with_display(n(8, Role::Panel), "block"),
                txt(9, "second message text"),
                with_display(n(10, Role::Panel), "block"),
                inline,
                txt(12, "inline label"),
            ]),
            list(1, &[2]),
            list(2, &[3, 8]),
            list(3, &[4, 5, 7]),
            list(5, &[6]),
            list(8, &[9, 10]),
            list(10, &[11]),
            list(11, &[12]),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, batch, &sem, &[]).unwrap();
        w.publish();
        let group = t.id_of(SrcNodeId(2)).unwrap();
        let m1 = t.id_of(SrcNodeId(3)).unwrap();
        let m2 = t.id_of(SrcNodeId(8)).unwrap();
        let (btn1, btn2) = r.with(|d| {
            let kids: Vec<DocNodeId> = d.children(group).collect();
            assert_eq!(kids.len(), 4, "messages and their two buttons: {kids:?}");
            assert_eq!(kids[0], m1);
            assert_eq!(kids[2], m2);
            for (host, b) in [(m1, kids[1]), (m2, kids[3])] {
                let info = d.node(b).and_then(|v| v.synth()).expect("synthetic button");
                assert_eq!(
                    info.kind,
                    SynthKind::Button { host, action: 1 },
                    "button immediately after its own host"
                );
                assert_eq!(d.parent(b), Some(group));
            }
            // The host's descendants stay complete and the buttons stay outside them.
            let m1_kids: Vec<DocNodeId> = d.children(m1).collect();
            assert_eq!(
                m1_kids,
                vec![
                    t.id_of(SrcNodeId(4)).unwrap(),
                    t.id_of(SrcNodeId(5)).unwrap(),
                    t.id_of(SrcNodeId(7)).unwrap()
                ]
            );
            assert!(d.children(m1).all(|k| k != kids[1]));
            assert!(d.children(m2).all(|k| k != kids[3]));
            (kids[1], kids[3])
        });
        // A descendant update re-composes the group without moving or duplicating a button.
        let mut update = vec![
            DocDelta::Upsert(vec![with_display(n(5, Role::Panel), "block")]),
            DocDelta::Settled { batch: 2 },
        ];
        update.push(list(3, &[4, 5, 7]));
        t.apply_fused(&mut w, update, &sem, &[SrcNodeId(5)])
            .unwrap();
        w.publish();
        r.with(|d| {
            let kids: Vec<DocNodeId> = d.children(group).collect();
            assert_eq!(kids, vec![m1, btn1, m2, btn2]);
            assert_eq!(d.synth_nodes(), 2);
        });
    }

    /// A synthetic button follows its host when the host moves to another observed parent.
    #[test]
    fn a_synthetic_button_follows_a_host_moved_between_parents() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        sem.vacts
            .insert(SrcNodeId(3), show_button_offer("Message menu"));
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                with_display(n(2, Role::Panel), "block"),
                with_display(n(3, Role::Panel), "block"),
                with_display(n(5, Role::Panel), "block"),
                with_display(n(6, Role::Panel), "block"),
            ]),
            list(1, &[2, 5]),
            list(2, &[3]),
            list(5, &[6]),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, batch, &sem, &[]).unwrap();
        w.publish();
        let group_a = t.id_of(SrcNodeId(2)).unwrap();
        let group_b = t.id_of(SrcNodeId(5)).unwrap();
        let m = t.id_of(SrcNodeId(3)).unwrap();
        let btn = r.with(|d| {
            let kids: Vec<DocNodeId> = d.children(group_a).collect();
            assert_eq!(kids.len(), 2);
            assert_eq!(kids[0], m);
            kids[1]
        });
        let moved = vec![
            DocDelta::Children {
                parent: SrcNodeId(2),
                children: smallvec::smallvec![],
            },
            DocDelta::Children {
                parent: SrcNodeId(5),
                children: smallvec::smallvec![SrcNodeId(6), SrcNodeId(3)],
            },
            DocDelta::Settled { batch: 2 },
        ];
        t.apply_fused(&mut w, moved, &sem, &[SrcNodeId(3)]).unwrap();
        w.publish();
        r.with(|d| {
            assert_eq!(d.children(group_a).collect::<Vec<_>>(), Vec::new());
            assert_eq!(
                d.children(group_b).collect::<Vec<_>>(),
                vec![t.id_of(SrcNodeId(6)).unwrap(), m, btn],
                "the existing button follows the host and stays right after it"
            );
            let info = d.node(btn).and_then(|v| v.synth()).expect("button kept");
            assert_eq!(info.kind, SynthKind::Button { host: m, action: 1 });
            assert_eq!(d.synth_nodes(), 1);
        });
    }

    fn checkable_offer(label: &str) -> Arc<gorca_model::VActs> {
        use gorca_model::{
            ActivateIntent, ShowAs, VActActivate, VActKind, VActOwner, VActStep, VActTarget,
            VAction, VActs, VerifyKind, VerifySpec,
        };
        Arc::new(VActs {
            actions: vec![VAction {
                owner: VActOwner {
                    id: Arc::from("p"),
                    name: Arc::from("P"),
                    first_party: true,
                    tainted: false,
                },
                id: 1,
                label: Arc::from(label),
                kind: VActKind::Toggle,
                primary: true,
                show: ShowAs::Checkbox,
                steps: smallvec::smallvec![VActStep::Activate(VActActivate {
                    target: VActTarget::Host,
                    intent: ActivateIntent::Toggle,
                    verify: Some(VerifySpec {
                        kind: VerifyKind::State,
                        within_ms: 300,
                    }),
                    web_events: true,
                })],
                basis: 1,
            }],
            selectors: Vec::new(),
        })
    }

    fn checkable_host_sem(
        role: SemRole,
        name: &str,
        check: Check,
        select: gorca_model::sem::Select,
    ) -> Arc<SemEntry> {
        let mut e = SemEntry {
            name: Some(Arc::from(name)),
            ..SemEntry::default()
        };
        e.sem.role = role;
        e.sem.check = check;
        e.sem.select = select;
        e.known.set(Group::Role, true);
        e.known.set(Group::Name, true);
        e.known.set(Group::Check, true);
        Arc::new(e)
    }

    /// A first-party `show = checkbox` offer builds a read-only leaf after its host: role
    /// Checkbox, state mirrored from the host's Check/Select facts, name composed from the
    /// stable label plus the host's published name; conflict and withdrawal dissolve it.
    #[test]
    fn a_virtual_checkable_mirrors_host_state_and_dissolves_on_conflict_or_withdraw() {
        use gorca_model::sem::{Select, SemRole};
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        let host = SrcNodeId(2);
        sem.vacts.insert(host, checkable_offer("Select message"));
        sem.entries.insert(
            host,
            checkable_host_sem(
                SemRole::ListItem,
                "Hello",
                Check::Off,
                Select::NotSelectable,
            ),
        );
        let build = |host_name: &str| {
            vec![
                DocDelta::Reset {
                    root: SrcNodeId(1),
                    nav_id: 1,
                },
                DocDelta::Upsert(vec![
                    with_display(n(1, Role::DocumentWeb), "block"),
                    with_display(named(n(2, Role::ListItem), host_name), "block"),
                    with_display(n(3, Role::Paragraph), "block"),
                ]),
                list(1, &[2, 3]),
                DocDelta::Settled { batch: 1 },
            ]
        };
        let batch = build("Hello");
        t.apply_fused(&mut w, batch, &sem, &[]).unwrap();
        w.publish();
        let host_id = t.id_of(host).unwrap();
        let other = t.id_of(SrcNodeId(3)).unwrap();
        let cid = r.with(|d| {
            let root = t.id_of(SrcNodeId(1)).unwrap();
            let kids: Vec<DocNodeId> = d.children(root).collect();
            assert_eq!(kids.len(), 3, "host, checkable, paragraph: {kids:?}");
            assert_eq!(kids[0], host_id);
            assert_eq!(kids[2], other);
            let c = kids[1];
            let v = d.node(c).unwrap();
            assert_eq!(v.role, SemRole::Checkbox);
            assert_eq!(v.name, Some("Select message, Hello"));
            let e = v.sem_ref().expect("published sem entry");
            assert_eq!(e.sem.check, Check::Off);
            assert_eq!(e.sem.name_from, NameFrom::Author);
            assert!(e.known.has(Group::Check));
            assert!(e.sem.flags.contains(SemFlags::SYNTHETIC));
            assert_eq!(e.sem_rev, 1);
            let info = v.synth().expect("synthetic");
            assert_eq!(
                info.kind,
                SynthKind::Checkable {
                    host: host_id,
                    action: 1
                }
            );
            assert_eq!(d.synth_nodes(), 1);
            c
        });
        // Host state changes via Select only and the name changes: same node, new mirror state,
        // composed name updated and sem_rev bumped.
        let mut sem2 = SynthSem::default();
        sem2.vacts.insert(host, checkable_offer("Select message"));
        sem2.entries.insert(
            host,
            checkable_host_sem(SemRole::ListItem, "Hola", Check::NotCheckable, Select::On),
        );
        t.apply_fused(
            &mut w,
            vec![
                DocDelta::Upsert(vec![with_display(
                    named(n(2, Role::ListItem), "Hola"),
                    "block",
                )]),
                DocDelta::Settled { batch: 2 },
            ],
            &sem2,
            &[host],
        )
        .unwrap();
        w.publish();
        r.with(|d| {
            let v = d.node(cid).unwrap();
            assert_eq!(v.name, Some("Select message, Hola"));
            let e = v.sem_ref().expect("sem");
            assert_eq!(e.sem.check, Check::On);
            assert_eq!(e.sem_rev, 2);
            assert_eq!(d.synth_nodes(), 1);
        });
        // Conflicting Check/Select facts dissolve the control.
        let mut sem3 = SynthSem::default();
        sem3.vacts.insert(host, checkable_offer("Select message"));
        sem3.entries.insert(
            host,
            checkable_host_sem(SemRole::ListItem, "Hola", Check::On, Select::Off),
        );
        t.apply_fused(&mut w, vec![], &sem3, &[host]).unwrap();
        w.publish();
        r.with(|d| {
            assert_eq!(d.synth_nodes(), 0);
            assert!(!d.contains(cid) && !d.is_attached(cid));
            let root = t.id_of(SrcNodeId(1)).unwrap();
            assert_eq!(d.children(root).collect::<Vec<_>>(), vec![host_id, other]);
        });
        // Restoring a conflict-free state rebuilds it.
        let mut sem4 = SynthSem::default();
        sem4.vacts.insert(host, checkable_offer("Select message"));
        sem4.entries.insert(
            host,
            checkable_host_sem(SemRole::ListItem, "Hola", Check::Off, Select::NotSelectable),
        );
        t.apply_fused(&mut w, vec![], &sem4, &[host]).unwrap();
        w.publish();
        let rebuilt = r.with(|d| {
            let root = t.id_of(SrcNodeId(1)).unwrap();
            let kids: Vec<DocNodeId> = d.children(root).collect();
            assert_eq!(kids.len(), 3);
            kids[1]
        });
        assert_ne!(rebuilt, cid);
        // Withdrawing the offer removes it.
        t.apply_fused(&mut w, vec![], &SynthSem::default(), &[host])
            .unwrap();
        w.publish();
        r.with(|d| {
            assert_eq!(d.synth_nodes(), 0);
            assert!(!d.contains(rebuilt));
            let root = t.id_of(SrcNodeId(1)).unwrap();
            assert_eq!(d.children(root).collect::<Vec<_>>(), vec![host_id, other]);
        });
    }

    /// A visible native checkable role in the host's subtree suppresses the virtual one;
    /// removing the native control lets it appear. Secret hosts are never wrapped.
    #[test]
    fn a_virtual_checkable_is_suppressed_by_native_controls_and_secret_hosts() {
        use gorca_model::sem::Select;
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        let host = SrcNodeId(2);
        sem.vacts.insert(host, checkable_offer("Select message"));
        sem.entries.insert(
            host,
            checkable_host_sem(
                SemRole::ListItem,
                "Message",
                Check::Off,
                Select::NotSelectable,
            ),
        );
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                with_display(n(2, Role::ListItem), "block"),
                with_display(n(3, Role::CheckBox), "inline-block"),
            ]),
            list(1, &[2]),
            list(2, &[3]),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, batch, &sem, &[]).unwrap();
        w.publish();
        let host_id = t.id_of(host).unwrap();
        r.with(|d| assert_eq!(d.synth_nodes(), 0, "native checkbox suppresses"));
        // Removing the native checkbox exposes the virtual one.
        t.apply_fused(
            &mut w,
            vec![
                DocDelta::Removed(vec![SrcNodeId(3)]),
                DocDelta::Settled { batch: 2 },
            ],
            &sem,
            &[SrcNodeId(3)],
        )
        .unwrap();
        w.publish();
        r.with(|d| {
            let root = t.id_of(SrcNodeId(1)).unwrap();
            assert_eq!(d.children(root).count(), 2);
            assert_eq!(d.synth_nodes(), 1);
        });
        // A native checkable appearing later dissolves the active virtual control; removing it
        // again restores the virtual one.
        t.apply_fused(
            &mut w,
            vec![
                DocDelta::Upsert(vec![with_display(n(4, Role::CheckBox), "inline-block")]),
                list(2, &[4]),
                DocDelta::Settled { batch: 3 },
            ],
            &sem,
            &[SrcNodeId(4)],
        )
        .unwrap();
        w.publish();
        r.with(|d| assert_eq!(d.synth_nodes(), 0, "new native checkbox dissolves it"));
        t.apply_fused(
            &mut w,
            vec![
                DocDelta::Removed(vec![SrcNodeId(4)]),
                DocDelta::Settled { batch: 4 },
            ],
            &sem,
            &[SrcNodeId(4)],
        )
        .unwrap();
        w.publish();
        r.with(|d| assert_eq!(d.synth_nodes(), 1, "removing native restores it"));
        // A secret host suppresses and dissolves it.
        let mut secret_sem = SynthSem::default();
        secret_sem
            .vacts
            .insert(host, checkable_offer("Select message"));
        let mut entry = checkable_host_sem(
            SemRole::ListItem,
            "Message",
            Check::Off,
            Select::NotSelectable,
        );
        Arc::make_mut(&mut entry).sem.flags |= SemFlags::SECRET;
        secret_sem.entries.insert(host, entry);
        t.apply_fused(&mut w, vec![], &secret_sem, &[host]).unwrap();
        w.publish();
        r.with(|d| {
            assert_eq!(d.synth_nodes(), 0, "secret host hides the control");
            assert_eq!(d.children(host_id).count(), 0);
        });
    }

    /// A virtual button and a virtual checkable on one host are both leaves right after the
    /// host, ordered by their action id; the shared 256-node limit is filled by
    /// [`virtual_controls_fill_the_shared_256_node_budget`].
    #[test]
    fn virtual_button_and_checkable_are_ordered_after_their_host() {
        use gorca_model::sem::Select;
        use gorca_model::{ShowAs, VActKind, VActOwner, VActStep, VActTarget, VAction};
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        let host = SrcNodeId(2);
        sem.vacts.insert(host, checkable_offer("Select message"));
        // The checkable action id is 1; a button action id 1 sorts before? Give button id 2 so
        // ordering by action id is unambiguous: checkable (1), button (2).
        let mut acts = sem.vacts.get(&host).unwrap().as_ref().clone();
        acts.actions.push(VAction {
            owner: VActOwner {
                id: Arc::from("p"),
                name: Arc::from("P"),
                first_party: true,
                tainted: false,
            },
            id: 2,
            label: Arc::from("Menu"),
            kind: VActKind::OpenMenu,
            primary: false,
            show: ShowAs::Button,
            steps: smallvec::smallvec![VActStep::Focus(VActTarget::Host)],
            basis: 1,
        });
        sem.vacts.insert(host, Arc::new(acts));
        sem.entries.insert(
            host,
            checkable_host_sem(
                SemRole::ListItem,
                "Message",
                Check::Off,
                Select::NotSelectable,
            ),
        );
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                with_display(n(2, Role::ListItem), "block"),
            ]),
            list(1, &[2]),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, batch, &sem, &[]).unwrap();
        w.publish();
        let host_id = t.id_of(host).unwrap();
        r.with(|d| {
            let root = t.id_of(SrcNodeId(1)).unwrap();
            let kids: Vec<DocNodeId> = d.children(root).collect();
            assert_eq!(kids.len(), 3);
            assert_eq!(kids[0], host_id);
            assert_eq!(d.node(kids[1]).unwrap().role, SemRole::Checkbox);
            assert_eq!(d.node(kids[2]).unwrap().role, SemRole::Button);
            assert_eq!(d.synth_nodes(), 2);
        });
    }

    /// The shared synthetic-node budget is really bounded: 300 hosts each offering a virtual
    /// button produce exactly 256 leaves and the remaining hosts get none.
    #[test]
    fn virtual_controls_fill_the_shared_256_node_budget() {
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        let hosts: Vec<u64> = (3..=302).collect();
        let mut ups = vec![
            with_display(n(1, Role::DocumentWeb), "block"),
            with_display(n(2, Role::Panel), "block"),
        ];
        for id in &hosts {
            ups.push(with_display(n(*id, Role::Panel), "block"));
            sem.vacts.insert(SrcNodeId(*id), show_button_offer("Menu"));
        }
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(ups),
            list(1, &[2]),
            list(2, &hosts),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, batch, &sem, &[]).unwrap();
        w.publish();
        r.with(|d| {
            assert_eq!(d.synth_nodes() as usize, MAX_SYNTH_NODES);
            let buttons = d
                .preorder()
                .filter(|id| d.node(*id).and_then(|v| v.synth()).is_some())
                .count();
            assert_eq!(buttons, MAX_SYNTH_NODES);
            let first = d
                .preorder()
                .find(|id| d.node(*id).and_then(|v| v.synth()).is_some())
                .expect("button");
            assert!(matches!(
                d.node(first).and_then(|v| v.synth()).map(|s| &s.kind),
                Some(SynthKind::Button { .. })
            ));
        });
    }

    /// A checkable follows its host across a parent move and leaves with the host.
    #[test]
    fn a_virtual_checkable_follows_its_host_and_leaves_with_it() {
        use gorca_model::sem::{Select, SemRole};
        let (mut w, r) = channel(1);
        let mut t = Translator::new();
        let mut sem = SynthSem::default();
        let host = SrcNodeId(2);
        sem.vacts.insert(host, checkable_offer("Select message"));
        sem.entries.insert(
            host,
            checkable_host_sem(
                SemRole::ListItem,
                "Hello",
                Check::Off,
                Select::NotSelectable,
            ),
        );
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_display(n(1, Role::DocumentWeb), "block"),
                with_display(n(2, Role::ListItem), "block"),
                with_display(n(3, Role::Paragraph), "block"),
                with_display(n(4, Role::Paragraph), "block"),
            ]),
            list(1, &[2, 3, 4]),
            DocDelta::Settled { batch: 1 },
        ];
        t.apply_fused(&mut w, batch, &sem, &[]).unwrap();
        w.publish();
        let root = t.id_of(SrcNodeId(1)).unwrap();
        let host_id = t.id_of(host).unwrap();
        let fourth = t.id_of(SrcNodeId(4)).unwrap();
        let cid = r.with(|d| {
            let kids: Vec<DocNodeId> = d.children(root).collect();
            assert_eq!(kids.len(), 4);
            assert_eq!(kids[0], host_id);
            kids[1]
        });
        // Move the host under node 4: the same checkable leaf follows right after it.
        t.apply_fused(
            &mut w,
            vec![
                list(1, &[3, 4]),
                list(4, &[2]),
                DocDelta::Settled { batch: 2 },
            ],
            &sem,
            &[host],
        )
        .unwrap();
        w.publish();
        r.with(|d| {
            assert_eq!(d.children(root).collect::<Vec<_>>()[1], fourth);
            let kids: Vec<DocNodeId> = d.children(fourth).collect();
            assert_eq!(kids, vec![host_id, cid], "control follows its host");
            assert_eq!(d.synth_nodes(), 1);
        });
        // Removing the host dissolves the control.
        t.apply_fused(
            &mut w,
            vec![
                list(4, &[]),
                DocDelta::Removed(vec![host]),
                DocDelta::Settled { batch: 3 },
            ],
            &sem,
            &[host],
        )
        .unwrap();
        w.publish();
        r.with(|d| {
            assert_eq!(d.synth_nodes(), 0);
            assert!(!d.contains(cid) && !d.is_attached(cid));
            assert_eq!(d.children(fourth).count(), 0);
        });
    }
}
