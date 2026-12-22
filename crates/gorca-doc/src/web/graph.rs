// SPDX-License-Identifier: GPL-3.0-or-later
//! GV-1..GV-5 adapter over [`WebDoc`]: document snapshots, stable paths and redaction.
//! Read-only over the published document; no IPC and no mutation.

use gorca_graph::{
    EdgeKind, GraphKeys, GraphLimits, GraphMeta, GraphScope, GraphSnapshot, NodeInfo, NodeProvider,
    Privacy, StablePath, build_snapshot, build_snapshot_with_ids,
};
use gorca_model::redact::{coded_entry_is_secret, entry_is_secret};
use gorca_model::sem::SemEntry;
use gorca_model::{DocId, DocNodeId, Epoch, StructFlags, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use super::cats::NodeFlags;
use super::doc::{NodeView, WebDoc};

/// Per-parent same-role sibling index maps for one document revision. Recomputed lazily after
/// any mutation (revision change); `StablePath` then reads each step in O(1) instead of scanning
/// the parent's children (R7 S2). The same revision entry caches the pre-order X-11 covered set
/// (R8-M1) so `StablePath::of` redacts continuation nodes and their subtrees without rescanning
/// the document per query.
type DocSiblingMap = Arc<HashMap<DocNodeId, u16>>;
type DocX11Set = Arc<HashSet<DocNodeId>>;

#[derive(Default)]
struct DocGraphCache {
    revision: u64,
    siblings: HashMap<DocNodeId, DocSiblingMap>,
    x11: Option<DocX11Set>,
}

type DocSiblingCache = Option<DocGraphCache>;

#[derive(Default)]
pub(crate) struct SiblingCache {
    inner: Mutex<DocSiblingCache>,
}

impl Clone for SiblingCache {
    /// A clone (a new publication copy) starts empty; it never shares a stale revision map.
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for SiblingCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SiblingCache(..)")
    }
}

impl SiblingCache {
    fn map_for(
        &self,
        revision: u64,
        parent: DocNodeId,
        compute: impl FnOnce() -> HashMap<DocNodeId, u16>,
    ) -> Arc<HashMap<DocNodeId, u16>> {
        {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !matches!(g.as_ref(), Some(c) if c.revision == revision) {
                *g = Some(DocGraphCache {
                    revision,
                    ..DocGraphCache::default()
                });
            }
            if let Some(c) = g.as_ref()
                && let Some(m) = c.siblings.get(&parent)
            {
                return Arc::clone(m);
            }
        }
        let computed = Arc::new(compute());
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(c) = g.as_mut()
            && c.revision == revision
        {
            c.siblings.insert(parent, Arc::clone(&computed));
        }
        computed
    }

    fn x11_for(&self, revision: u64, compute: impl FnOnce() -> HashSet<DocNodeId>) -> DocX11Set {
        {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !matches!(g.as_ref(), Some(c) if c.revision == revision) {
                *g = Some(DocGraphCache {
                    revision,
                    ..DocGraphCache::default()
                });
            }
            if let Some(c) = g.as_ref()
                && let Some(set) = &c.x11
            {
                return Arc::clone(set);
            }
        }
        let computed = Arc::new(compute());
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(c) = g.as_mut()
            && c.revision == revision
        {
            c.x11 = Some(Arc::clone(&computed));
        }
        computed
    }
}

impl WebDoc {
    /// GV-3 snapshot of the whole document (`Document` scope, default document id and metadata).
    ///
    /// The default id is `DocId(0)`; the document actor that knows the real id and application
    /// metadata calls [`WebDoc::graph_snapshot_for`].
    pub fn graph_snapshot(&self, limits: GraphLimits) -> GraphSnapshot {
        self.graph_snapshot_for(
            DocId(0),
            GraphMeta::default(),
            limits,
            GraphKeys::process_keys(),
            Epoch::ZERO,
        )
    }

    /// GV-3 document snapshot with explicit document id, metadata, keys and epoch.
    pub fn graph_snapshot_for(
        &self,
        doc: DocId,
        meta: GraphMeta,
        limits: GraphLimits,
        keys: GraphKeys,
        epoch: Epoch,
    ) -> GraphSnapshot {
        let provider = DocProvider { doc: self, meta };
        build_snapshot(&provider, GraphScope::Document(doc), limits, keys, epoch)
    }

    /// [`WebDoc::graph_snapshot_for`] plus the [`DocNodeId`] aligned with each node
    /// (ADR-0036 §5.1).
    pub fn graph_snapshot_for_with_ids(
        &self,
        doc: DocId,
        meta: GraphMeta,
        limits: GraphLimits,
        keys: GraphKeys,
        epoch: Epoch,
    ) -> (GraphSnapshot, Arc<[DocNodeId]>) {
        let provider = DocProvider { doc: self, meta };
        build_snapshot_with_ids(&provider, GraphScope::Document(doc), limits, keys, epoch)
    }

    /// GV-1 stable path of `id` with explicit keys and application metadata.
    pub fn stable_path_with(
        &self,
        id: DocNodeId,
        keys: GraphKeys,
        meta: GraphMeta,
    ) -> Option<StablePath> {
        let provider = DocProvider { doc: self, meta };
        StablePath::of(&provider, id, keys)
    }

    /// GV-1 stable path of `id` using the process keys and default metadata.
    pub fn stable_path(&self, id: DocNodeId) -> Option<StablePath> {
        self.stable_path_with(id, GraphKeys::process_keys(), GraphMeta::default())
    }
}

struct DocProvider<'a> {
    doc: &'a WebDoc,
    meta: GraphMeta,
}

fn role_of(view: &NodeView<'_>) -> u16 {
    view.sem_ref().map_or(view.role, |e| e.sem.role).code()
}

fn secret_of(view: &NodeView<'_>, sem: Option<&SemEntry>) -> bool {
    let flags = sem.map_or(0, |e| e.sem.flags.bits());
    sem.is_some_and(entry_is_secret) || coded_entry_is_secret(view.role.code(), flags)
}

impl NodeProvider for DocProvider<'_> {
    type Id = DocNodeId;

    fn root(&self) -> Option<DocNodeId> {
        self.doc.root()
    }

    fn children(&self, id: DocNodeId, f: &mut dyn FnMut(DocNodeId)) {
        for c in self.doc.children(id) {
            f(c);
        }
    }

    fn child_count(&self, id: DocNodeId) -> u16 {
        self.doc
            .child_count(id)
            .map_or(0, |n| u16::try_from(n).unwrap_or(u16::MAX))
    }

    fn parent(&self, id: DocNodeId) -> Option<DocNodeId> {
        if Some(id) == self.doc.root() {
            None
        } else {
            self.doc.parent(id)
        }
    }

    fn sibling_index(&self, id: DocNodeId) -> u16 {
        if Some(id) == self.doc.root() {
            return 0;
        }
        if self.doc.node(id).is_none() {
            return 0;
        }
        let Some(parent) = self.doc.parent(id) else {
            return 0;
        };
        let map = self
            .doc
            .graph_siblings
            .map_for(self.doc.revision(), parent, || {
                let mut next: HashMap<u16, u16> = HashMap::new();
                let mut out: HashMap<DocNodeId, u16> = HashMap::new();
                for sib in self.doc.children(parent) {
                    if let Some(v) = self.doc.node(sib) {
                        let r = role_of(&v);
                        let idx = next.entry(r).or_insert(0);
                        out.insert(sib, *idx);
                        *idx = idx.saturating_add(1);
                    }
                }
                out
            });
        map.get(&id).copied().unwrap_or(0)
    }

    fn with_info(&self, id: DocNodeId, f: &mut dyn FnMut(&NodeInfo<'_>)) -> bool {
        let Some(view) = self.doc.node(id) else {
            return false;
        };
        let sem = view.sem_ref();
        let value_text = match view.field_value() {
            Some(Value::Text(t)) => Some(t.as_ref()),
            _ => None,
        };
        let sem_text = sem
            .and_then(|e| e.sem.text.as_deref())
            .and_then(|t| t.value_text.as_deref());
        let mut struct_flags = StructFlags::empty();
        if !view.flags.contains(NodeFlags::HIDDEN) {
            struct_flags |= StructFlags::SHOWING | StructFlags::VISIBLE;
        }
        if view.flags.contains(NodeFlags::FOCUSABLE) {
            struct_flags |= StructFlags::FOCUSABLE;
        }
        let info = NodeInfo {
            role: role_of(&view),
            sem_flags: sem.map_or(0, |e| e.sem.flags.bits()),
            struct_flags: struct_flags.bits(),
            struct_known: true,
            name: sem.and_then(|e| e.name.as_deref()).or(view.name),
            description: sem.and_then(|e| e.sem.description()),
            text: view.text.or(value_text).or(sem_text),
            bounds: None,
            sem_rev: sem.map_or(0, |e| e.sem_rev),
            secret: secret_of(&view, sem),
        };
        f(&info);
        true
    }

    fn role(&self, id: DocNodeId) -> Option<u16> {
        self.doc.node(id).map(|v| role_of(&v))
    }

    fn relations(&self, _id: DocNodeId, _f: &mut dyn FnMut(EdgeKind, DocNodeId)) {
        // WebDoc stores no node relations yet; Child/FlowNext and geometry cover the document.
    }

    fn app(&self) -> gorca_graph::AppStableId {
        self.meta.app
    }

    fn toolkit(&self) -> u8 {
        self.meta.toolkit
    }

    fn privacy(&self) -> Privacy {
        Privacy {
            app_sensitive: self.meta.app_sensitive,
            terminal_content_allowed: false,
        }
    }

    fn x11_covered(&self) -> Arc<HashSet<DocNodeId>> {
        let revision = self.doc.revision();
        self.doc
            .graph_siblings
            .x11_for(revision, || gorca_graph::privacy::x11_covered_ids(self))
    }

    fn revision(&self) -> u64 {
        self.doc.revision()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::NodeData;
    use crate::web::cats::PropsPatch;
    use crate::web::ops::DocOp;
    use crate::web::synth::page;
    use crate::web::{NodeSpec, SubtreeSpec};
    use gorca_graph::{AppStableId, EdgeKind, StablePath, TOOLKIT_GECKO, to_jsonl};
    use gorca_model::sem::{SemFlags, SemRole};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn build(spec: SubtreeSpec) -> WebDoc {
        let mut d = WebDoc::new(1);
        d.apply(&DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(spec),
        })
        .expect("insert");
        d
    }

    fn meta() -> GraphMeta {
        GraphMeta::new(
            AppStableId::from_identity(Some("firefox.desktop"), None, "Firefox"),
            TOOLKIT_GECKO,
            false,
        )
    }

    fn keys() -> GraphKeys {
        GraphKeys::from_parts([7; 16], [9; 16])
    }

    #[test]
    fn document_snapshot_is_deterministic_bounded_and_structural() {
        let d = build(page(200, 42));
        let a = d.graph_snapshot_for(
            DocId(3),
            meta(),
            GraphLimits::default(),
            keys(),
            Epoch::ZERO,
        );
        let b = d.graph_snapshot_for(
            DocId(3),
            meta(),
            GraphLimits::default(),
            keys(),
            Epoch::ZERO,
        );
        assert_eq!(a.scope, GraphScope::Document(DocId(3)));
        assert_eq!(a.node_count(), b.node_count());
        assert_eq!(a.nodes, b.nodes);
        assert_eq!(a.edge_targets, b.edge_targets);
        assert_eq!(a.edge_kinds, b.edge_kinds);
        assert_eq!(a.nodes[0].depth, 0);
        assert_eq!(a.nodes[0].toolkit, TOOLKIT_GECKO);
        assert!(a.edges_of(0).any(|(to, k)| to == 1 && k == EdgeKind::Child));
        assert!(
            a.edges_of(0)
                .any(|(to, k)| to == 1 && k == EdgeKind::FlowNext)
        );
        assert!(!a.truncated);
        // Bounds: CSR offsets are len + 1 and monotone.
        assert_eq!(a.edge_offsets.len(), a.node_count() + 1);
        assert!(a.edge_offsets.windows(2).all(|w| w[0] <= w[1]));
        // Deterministic truncation.
        let lim = GraphLimits {
            max_nodes: 17,
            include_geometry: false,
        };
        let t1 = d.graph_snapshot_for(DocId(3), meta(), lim, keys(), Epoch::ZERO);
        let t2 = d.graph_snapshot_for(DocId(3), meta(), lim, keys(), Epoch::ZERO);
        assert_eq!(t1.node_count(), 17);
        assert!(t1.truncated);
        assert_eq!(t1.nodes, t2.nodes);
        // Default signature produces a Document scope too.
        let def = d.graph_snapshot(GraphLimits::default());
        assert!(matches!(def.scope, GraphScope::Document(_)));
        assert_eq!(def.node_count(), d.live_len());
    }

    #[test]
    fn stable_path_is_o_depth_and_survives_reload() {
        let d = build(page(80, 4));
        let target = d
            .preorder()
            .filter(|id| d.node(*id).is_some_and(|v| v.role == SemRole::Link))
            .nth(3)
            .expect("link");
        let p1 = d.stable_path_with(target, keys(), meta()).expect("path");
        let p2 = d
            .stable_path_with(target, GraphKeys::from_parts([7; 16], [11; 16]), meta())
            .expect("path");
        assert_eq!(p1, p2, "persistent key only; per-run differs");
        // A rebuilt document (SPA reload) with the same logical tree gives the same path.
        let d2 = build(page(80, 4));
        let target2 = d2
            .preorder()
            .filter(|id| d2.node(*id).is_some_and(|v| v.role == SemRole::Link))
            .nth(3)
            .expect("link");
        let p3 = d2.stable_path_with(target2, keys(), meta()).expect("path");
        assert_eq!(p1, p3);
        assert!(p1.depth >= 2);
        // The target is a Link and sits at a same-role sibling index below its parent.
        let last = p1.steps[usize::from(p1.depth) - 1];
        assert_eq!(last.role, SemRole::Link.code());
        assert_ne!(last.name_hash, 0);
    }

    fn repeated_section_page(sections: usize, links: usize) -> SubtreeSpec {
        let sections_spec: Vec<SubtreeSpec> = (0..sections)
            .map(|s| {
                let mut children = Vec::with_capacity(links + 2);
                children.push(SubtreeSpec::leaf(
                    NodeSpec::new(SemRole::Heading)
                        .level(2)
                        .name(&format!("heading-{s}")),
                ));
                for l in 0..links {
                    children.push(SubtreeSpec::leaf(
                        NodeSpec::new(SemRole::Link).name(&format!("link-{s}-{l}")),
                    ));
                }
                children.push(SubtreeSpec::leaf(
                    NodeSpec::new(SemRole::Button).name(&format!("button-{s}")),
                ));
                SubtreeSpec::with_children(
                    NodeSpec::new(SemRole::Region).name(&format!("section-{s}")),
                    children,
                )
            })
            .collect();
        SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), sections_spec)
    }

    fn named_id(d: &WebDoc, name: &str) -> DocNodeId {
        d.preorder()
            .find(|id| d.node(*id).and_then(|v| v.name) == Some(name))
            .expect("named node")
    }

    fn logical_paths(d: &WebDoc) -> HashMap<(u16, String), StablePath> {
        let mut out = HashMap::new();
        for id in d.preorder() {
            let Some(v) = d.node(id) else { continue };
            if !matches!(v.role, SemRole::Link | SemRole::Heading | SemRole::Button) {
                continue;
            }
            let Some(name) = v.name else { continue };
            if let Some(p) = d.stable_path_with(id, keys(), meta()) {
                out.insert((v.role.code(), name.to_owned()), p);
            }
        }
        out
    }

    #[test]
    fn stable_path_recall_on_mutating_spa_reload_fixture_at_least_95_percent() {
        // Repeated section shapes and all target roles, then a realistic SPA reload mutates the
        // existing tree in place: insert before links, reorder two siblings, remove a link,
        // rename a sibling and append a new section. The recall fixture is no longer monotone.
        let sections = 40usize;
        let links = 8usize;
        let mut d = build(repeated_section_page(sections, links));
        let before = logical_paths(&d);
        assert_eq!(before.len(), sections * (links + 2));

        let s0 = named_id(&d, "section-0");
        let first_link = named_id(&d, "link-0-0");
        let inserted = SubtreeSpec::leaf(NodeSpec::new(SemRole::Link).name("link-new"));
        d.apply(&DocOp::InsertSubtree {
            parent: Some(s0),
            before: Some(first_link),
            subtree: Arc::new(inserted),
        })
        .expect("insert before links");

        let s1 = named_id(&d, "section-1");
        let mut order: Vec<DocNodeId> = d.children(s1).collect();
        let p0 = order
            .iter()
            .position(|id| d.node(*id).and_then(|v| v.name) == Some("link-1-0"))
            .expect("link-1-0");
        let p1 = order
            .iter()
            .position(|id| d.node(*id).and_then(|v| v.name) == Some("link-1-1"))
            .expect("link-1-1");
        order.swap(p0, p1);
        d.apply(&DocOp::ReorderChildren { parent: s1, order })
            .expect("reorder siblings");

        let removed = named_id(&d, "link-2-4");
        d.apply(&DocOp::RemoveSubtree { id: removed })
            .expect("remove link");

        let renamed = named_id(&d, "link-3-0");
        d.apply(&DocOp::SetProps {
            id: renamed,
            patch: PropsPatch {
                name: Some(Some(Arc::from("link-3-0-renamed"))),
                ..Default::default()
            },
        })
        .expect("rename sibling");

        let root = d.root().expect("root");
        let fresh = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Region).name("fresh-section"),
            vec![
                SubtreeSpec::leaf(NodeSpec::new(SemRole::Heading).name("fresh-heading")),
                SubtreeSpec::leaf(NodeSpec::new(SemRole::Link).name("fresh-link")),
            ],
        );
        d.apply(&DocOp::InsertSubtree {
            parent: Some(root),
            before: None,
            subtree: Arc::new(fresh),
        })
        .expect("append fresh section");

        let after = logical_paths(&d);
        let mut surviving = 0usize;
        let mut unchanged = 0usize;
        for (key, before_path) in &before {
            if let Some(after_path) = after.get(key) {
                surviving += 1;
                if before_path == after_path {
                    unchanged += 1;
                }
            }
        }
        assert_eq!(surviving, before.len() - 2, "removed and renamed nodes");
        assert_eq!(
            unchanged,
            surviving - 13,
            "8 inserted-before + 2 reordered + 3 remove-before paths shifted"
        );
        let recall = (unchanged * 100) / surviving;
        assert!(recall >= 95, "recall {recall}% ({unchanged}/{surviving})");
        assert!(!after.contains_key(&(SemRole::Link.code(), "link-2-4".to_owned())));
        assert!(after.contains_key(&(SemRole::Link.code(), "link-new".to_owned())));
        assert!(after.contains_key(&(SemRole::Link.code(), "link-3-0-renamed".to_owned())));
    }

    fn wide_page(links: usize) -> SubtreeSpec {
        let children: Vec<SubtreeSpec> = (0..links)
            .map(|i| SubtreeSpec::leaf(NodeSpec::new(SemRole::Link).name(&format!("l-{i}"))))
            .collect();
        SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), children)
    }

    fn time_wide_paths(d: &WebDoc) -> Duration {
        let ids: Vec<DocNodeId> = d
            .preorder()
            .filter(|id| d.node(*id).is_some_and(|v| v.role == SemRole::Link))
            .collect();
        let start = Instant::now();
        for id in &ids {
            assert!(d.stable_path_with(*id, keys(), meta()).is_some());
        }
        start.elapsed()
    }

    #[test]
    fn stable_path_wide_siblings_cost_is_linear_not_quadratic() {
        // R7 S2: the per-parent sibling map is built once per revision; 4x siblings must take
        // roughly 4x the time, not 16x (the old per-step scan).
        let small = build(wide_page(1000));
        let big = build(wide_page(4000));
        let t_small = time_wide_paths(&small);
        let t_big = time_wide_paths(&big);
        assert!(
            t_big <= t_small * 12 + Duration::from_millis(20),
            "wide sibling paths look quadratic: 1000={t_small:?}, 4000={t_big:?}"
        );
        assert!(
            t_big < Duration::from_millis(500),
            "4000 wide-sibling paths took {t_big:?}"
        );
        // The cached map reflects order and revision: a new first sibling shifts every index.
        let before: Vec<u16> = (0..8)
            .map(|i| {
                let id = named_id(&big, &format!("l-{i}"));
                big.stable_path_with(id, keys(), meta())
                    .expect("path")
                    .steps[0]
                    .index
            })
            .collect();
        assert_eq!(before, (0..8).collect::<Vec<_>>());
        let mut big = big;
        let root = big.root().expect("root");
        let first = named_id(&big, "l-0");
        big.apply(&DocOp::InsertSubtree {
            parent: Some(root),
            before: Some(first),
            subtree: Arc::new(SubtreeSpec::leaf(
                NodeSpec::new(SemRole::Link).name("l-new"),
            )),
        })
        .expect("insert first");
        let shifted = named_id(&big, "l-0");
        let path = big.stable_path_with(shifted, keys(), meta()).expect("path");
        assert_eq!(
            path.steps[0].index, 1,
            "cache invalidated on revision change"
        );
    }

    #[test]
    fn canaries_in_password_document_node_and_x5_never_reach_outputs() {
        let secret_data = NodeData {
            sem: Some(Arc::new(SemEntry {
                sem: gorca_model::sem::Semantics {
                    role: SemRole::TextBox,
                    flags: SemFlags::SECRET,
                    ..Default::default()
                },
                name: Some(Arc::from("token-name-canary")),
                ..Default::default()
            })),
            ..Default::default()
        };
        let spec = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![
                SubtreeSpec::leaf(
                    NodeSpec::new(SemRole::TextBox)
                        .name("password-name-canary")
                        .text("hunter2-canary")
                        .data(Arc::new(secret_data)),
                ),
                SubtreeSpec::leaf(
                    NodeSpec::new(SemRole::StaticText)
                        .name("Password:")
                        .text("x11-canary"),
                ),
                SubtreeSpec::with_children(
                    NodeSpec::new(SemRole::Terminal).name("terminal-canary"),
                    vec![SubtreeSpec::leaf(
                        NodeSpec::new(SemRole::StaticText).text("term-line-canary"),
                    )],
                ),
            ],
        );
        let d = build(spec);
        let s = d.graph_snapshot_for(
            DocId(1),
            meta(),
            GraphLimits::default(),
            keys(),
            Epoch::ZERO,
        );
        let out = String::from_utf8(to_jsonl(&s)).expect("utf8");
        for canary in [
            "hunter2-canary",
            "token-name-canary",
            "password-name-canary",
            "x11-canary",
            "Password:",
            "terminal-canary",
            "term-line-canary",
        ] {
            assert!(!out.contains(canary), "leaked {canary}");
        }
        // Secret node and terminal subtree are redacted; roles remain.
        assert!(s.nodes[1].redacted);
        assert!(s.nodes[2].redacted, "X-11 prompt line");
        assert_eq!(s.nodes[3].role, SemRole::Terminal.code());
        assert!(s.nodes[3].redacted && s.nodes[4].redacted);
        // X-5 app metadata redacts the whole document snapshot.
        let x5 = GraphMeta::new(meta().app, TOOLKIT_GECKO, true);
        let sx = d.graph_snapshot_for(DocId(1), x5, GraphLimits::default(), keys(), Epoch::ZERO);
        assert!(
            sx.nodes
                .iter()
                .all(|n| n.redacted && n.name_hash == 0 && n.text_len == 0)
        );
        // Stable path at and below a secret node carries zero hashes.
        let field = d_id_where(&d, |v| v.name == Some("password-name-canary"));
        let p = d.stable_path_with(field, keys(), meta()).expect("path");
        assert_eq!(p.steps[usize::from(p.depth) - 1].name_hash, 0);
    }

    #[test]
    fn x11_prompt_state_carries_across_document_siblings_into_jsonl() {
        // R7 M3: "Password:" covers the next three lines even when they live on sibling nodes.
        let spec = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![
                SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).name("Password:")),
                SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).name("hunter2-canary")),
                SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).name("second-line-canary")),
                SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).name("third-line-canary")),
                SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).name("ordinary-after")),
            ],
        );
        let d = build(spec);
        let s = d.graph_snapshot_for(
            DocId(1),
            meta(),
            GraphLimits::default(),
            keys(),
            Epoch::ZERO,
        );
        assert_eq!(s.nodes.len(), 6);
        for i in 1..=4 {
            let n = s.nodes[i];
            assert!(n.redacted, "document node {i} must be redacted");
            assert_eq!(
                (n.name_len, n.desc_len, n.text_len),
                (0, 0, 0),
                "node {i} leaks a length"
            );
            assert_eq!(
                (n.name_hash, n.desc_hash, n.stable_hash),
                (0, 0, 0),
                "node {i} leaks a hash"
            );
        }
        assert!(
            !s.nodes[5].redacted,
            "ordinary node after the prompt window"
        );
        assert!(s.nodes[5].name_hash != 0 && s.nodes[5].name_len > 0);
        let out = String::from_utf8(to_jsonl(&s)).expect("utf8");
        for canary in [
            "Password:",
            "hunter2-canary",
            "second-line-canary",
            "third-line-canary",
        ] {
            assert!(!out.contains(canary), "leaked {canary}");
        }
    }

    #[test]
    fn x11_prompt_redacts_document_stable_paths_including_a_descendant() {
        let spec = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![
                SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).name("Password:")),
                SubtreeSpec::with_children(
                    NodeSpec::new(SemRole::StaticText).name("hunter2-canary"),
                    vec![SubtreeSpec::leaf(
                        NodeSpec::new(SemRole::StaticText).name("descendant-canary"),
                    )],
                ),
                SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).name("second-line-canary")),
                SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).name("ordinary-after")),
            ],
        );
        let d = build(spec);
        let k = keys();
        let s = d.graph_snapshot_for(DocId(1), meta(), GraphLimits::default(), k, Epoch::ZERO);
        // Pre-order: 0 root, 1 prompt, 2 value, 3 descendant, 4 second, 5 ordinary.
        for i in 1..=4 {
            let n = s.nodes[i];
            assert!(n.redacted, "document snapshot node {i} must be redacted");
            assert_eq!(
                (n.name_len, n.desc_len, n.text_len),
                (0, 0, 0),
                "node {i} leaks a length"
            );
            assert_eq!(
                (n.name_hash, n.desc_hash, n.stable_hash),
                (0, 0, 0),
                "node {i} leaks a hash"
            );
        }
        assert!(!s.nodes[5].redacted);

        let canary_step = u32::try_from(
            gorca_graph::hash::hash64(k.persistent(), b"name", b"hunter2-canary") >> 32,
        )
        .unwrap();
        let prompt = d_id_where(&d, |v| v.name == Some("Password:"));
        let value = d_id_where(&d, |v| v.name == Some("hunter2-canary"));
        let descendant = d_id_where(&d, |v| v.name == Some("descendant-canary"));
        let second = d_id_where(&d, |v| v.name == Some("second-line-canary"));
        let ordinary = d_id_where(&d, |v| v.name == Some("ordinary-after"));
        let p_prompt = d.stable_path_with(prompt, k, meta()).expect("prompt path");
        let p_value = d.stable_path_with(value, k, meta()).expect("value path");
        let p_desc = d
            .stable_path_with(descendant, k, meta())
            .expect("descendant path");
        let p_second = d.stable_path_with(second, k, meta()).expect("second path");
        let p_ordinary = d
            .stable_path_with(ordinary, k, meta())
            .expect("ordinary path");
        assert_eq!(p_prompt.steps[usize::from(p_prompt.depth) - 1].name_hash, 0);
        let value_step = p_value.steps[usize::from(p_value.depth) - 1];
        assert_eq!(value_step.name_hash, 0);
        assert_ne!(
            value_step.name_hash, canary_step,
            "persistent hash oracle for the covered value"
        );
        assert_eq!(value_step.role, SemRole::StaticText.code());
        for i in 0..usize::from(p_desc.depth) {
            assert_eq!(p_desc.steps[i].name_hash, 0, "descendant step {i}");
        }
        assert_eq!(p_second.steps[usize::from(p_second.depth) - 1].name_hash, 0);
        assert_ne!(
            p_ordinary.steps[usize::from(p_ordinary.depth) - 1].name_hash,
            0
        );
        let out = String::from_utf8(to_jsonl(&s)).expect("utf8");
        for canary in [
            "Password:",
            "hunter2-canary",
            "descendant-canary",
            "second-line-canary",
        ] {
            assert!(!out.contains(canary), "leaked {canary}");
        }
    }

    fn d_id_where(d: &WebDoc, pred: impl Fn(&NodeView<'_>) -> bool) -> DocNodeId {
        d.preorder()
            .find(|id| d.node(*id).is_some_and(|v| pred(&v)))
            .expect("node")
    }
}
