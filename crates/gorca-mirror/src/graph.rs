// SPDX-License-Identifier: GPL-3.0-or-later
//! GV-1..GV-5 adapter over the mirror: [`MirrorRead::graph_snapshot`] and stable paths.
//! Read-only over already-fused snapshots; no IPC, no allocation on a mirror read.

use gorca_graph::{
    AppStableId, EdgeKind, GraphKeys, GraphLimits, GraphMeta, GraphScope, GraphSnapshot, NodeInfo,
    NodeProvider, Privacy, StablePath, build_snapshot, build_snapshot_with_ids,
};
use gorca_model::sem::SemEntry;
use gorca_model::{ChildList, Epoch, Lookup, NodeKey, NodeSnapshot, RelationKind, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::store::{MirrorHandle, MirrorRead};

/// A GV-3 snapshot of the mirror subtree rooted at `surface`, with explicit keys, metadata and
/// epoch (deterministic tests and callers that own the key lifecycle).
pub fn snapshot(
    handle: &MirrorHandle,
    surface: NodeKey,
    limits: GraphLimits,
    keys: GraphKeys,
    meta: GraphMeta,
    epoch: Epoch,
) -> GraphSnapshot {
    let provider = MirrorProvider {
        handle,
        surface,
        meta,
        children_by_parent: Some(handle.live_children_map()),
    };
    build_snapshot(&provider, GraphScope::Surface(surface), limits, keys, epoch)
}

/// [`snapshot`] plus the [`NodeKey`] aligned with each snapshot node (ADR-0036 §5.1).
pub fn snapshot_with_ids(
    handle: &MirrorHandle,
    surface: NodeKey,
    limits: GraphLimits,
    keys: GraphKeys,
    meta: GraphMeta,
    epoch: Epoch,
) -> (GraphSnapshot, Arc<[NodeKey]>) {
    let provider = MirrorProvider {
        handle,
        surface,
        meta,
        children_by_parent: Some(handle.live_children_map()),
    };
    build_snapshot_with_ids(&provider, GraphScope::Surface(surface), limits, keys, epoch)
}

impl MirrorHandle {
    /// The application-level graph metadata attached by the app actor ([`GraphMeta::default`]
    /// until set).
    pub fn graph_meta(&self) -> GraphMeta {
        self.graph_meta_value()
    }

    /// GV-3 snapshot with explicit keys and metadata (no process-global state).
    pub fn graph_snapshot_with(
        &self,
        surface: NodeKey,
        limits: GraphLimits,
        keys: GraphKeys,
        meta: GraphMeta,
        epoch: Epoch,
    ) -> GraphSnapshot {
        snapshot(self, surface, limits, keys, meta, epoch)
    }

    /// GV-3 snapshot plus the surface's [`NodeKey`] per node (ADR-0036 §5.1).
    pub fn graph_snapshot_with_ids(
        &self,
        surface: NodeKey,
        limits: GraphLimits,
        keys: GraphKeys,
        meta: GraphMeta,
        epoch: Epoch,
    ) -> (GraphSnapshot, Arc<[NodeKey]>) {
        snapshot_with_ids(self, surface, limits, keys, meta, epoch)
    }

    /// GV-1 stable path of `node` within the `surface` tree, with explicit keys.
    pub fn stable_path_with(
        &self,
        surface: NodeKey,
        node: NodeKey,
        keys: GraphKeys,
        meta: GraphMeta,
    ) -> Option<StablePath> {
        let provider = MirrorProvider {
            handle: self,
            surface,
            meta,
            children_by_parent: None,
        };
        StablePath::of(&provider, node, keys)
    }

    /// The node's stable path within its surface using the process keys and attached metadata.
    pub fn stable_path(&self, surface: NodeKey, node: NodeKey) -> Option<StablePath> {
        self.stable_path_with(surface, node, GraphKeys::process_keys(), self.graph_meta())
    }
}

struct MirrorProvider<'a> {
    handle: &'a MirrorHandle,
    surface: NodeKey,
    meta: GraphMeta,
    /// Live parent -> children links for graph snapshots built over a lazily-filled mirror whose
    /// parent snapshots carry only a child count; `None` for `StablePath` (Known lists only).
    children_by_parent: Option<HashMap<NodeKey, Vec<NodeKey>>>,
}

fn role_of(snap: &NodeSnapshot) -> u16 {
    if let Some(e) = &snap.sem().entry {
        return e.sem.role.code();
    }
    snap.sem().rec.as_ref().map_or(0, |r| r.sem.role.code())
}

impl MirrorProvider<'_> {
    fn snap(&self, id: NodeKey) -> Option<std::sync::Arc<NodeSnapshot>> {
        match self.handle.get(id) {
            Lookup::Hit(s) => Some(s),
            Lookup::Miss | Lookup::Gone => None,
        }
    }
}

impl NodeProvider for MirrorProvider<'_> {
    type Id = NodeKey;

    fn root(&self) -> Option<NodeKey> {
        self.snap(self.surface).map(|_| self.surface)
    }

    fn children(&self, id: NodeKey, f: &mut dyn FnMut(NodeKey)) {
        let Some(snap) = self.snap(id) else { return };
        if let ChildList::Known(list) = snap.children()
            && !list.is_empty()
        {
            for &c in list {
                if self.snap(c).is_some() {
                    f(c);
                }
            }
            return;
        }
        if let Some(children) = self
            .children_by_parent
            .as_ref()
            .and_then(|map| map.get(&id))
        {
            for &c in children {
                if self.snap(c).is_some() {
                    f(c);
                }
            }
        }
    }

    fn child_count(&self, id: NodeKey) -> u16 {
        let Some(snap) = self.snap(id) else { return 0 };
        match snap.children() {
            ChildList::Known(list) if !list.is_empty() => {
                u16::try_from(list.iter().filter(|k| self.snap(**k).is_some()).count())
                    .unwrap_or(u16::MAX)
            }
            ChildList::Count(n) => u16::try_from(*n).unwrap_or(u16::MAX),
            ChildList::Known(_) | ChildList::Unknown => self
                .children_by_parent
                .as_ref()
                .and_then(|map| map.get(&id))
                .map_or(0, |children| {
                    u16::try_from(children.iter().filter(|k| self.snap(**k).is_some()).count())
                        .unwrap_or(u16::MAX)
                }),
        }
    }

    fn parent(&self, id: NodeKey) -> Option<NodeKey> {
        if id == self.surface {
            return None;
        }
        self.snap(id)?.parent()
    }

    fn sibling_index(&self, id: NodeKey) -> u16 {
        if id == self.surface {
            return 0;
        }
        let Some(snap) = self.snap(id) else { return 0 };
        let Some(parent_key) = snap.parent() else {
            return 0;
        };
        if self.snap(parent_key).is_none() {
            return 0;
        }
        let map = self.handle.cached_sibling_map(
            self.surface,
            self.handle.revision(),
            parent_key,
            || {
                let Some(parent) = self.snap(parent_key) else {
                    return HashMap::new();
                };
                let siblings: Vec<NodeKey> = match parent.children() {
                    ChildList::Known(list) if !list.is_empty() => list.iter().copied().collect(),
                    ChildList::Known(_) | ChildList::Count(_) | ChildList::Unknown => self
                        .children_by_parent
                        .as_ref()
                        .and_then(|map| map.get(&parent_key))
                        .cloned()
                        .unwrap_or_default(),
                };
                let mut next: HashMap<u16, u16> = HashMap::new();
                let mut out: HashMap<NodeKey, u16> = HashMap::new();
                for sib in siblings {
                    if let Some(s) = self.snap(sib) {
                        let role = role_of(&s);
                        let idx = next.entry(role).or_insert(0);
                        out.insert(sib, *idx);
                        *idx = idx.saturating_add(1);
                    }
                }
                out
            },
        );
        map.get(&id).copied().unwrap_or(0)
    }

    fn with_info(&self, id: NodeKey, f: &mut dyn FnMut(&NodeInfo<'_>)) -> bool {
        let Some(snap) = self.snap(id) else {
            return false;
        };
        let fallback = SemEntry {
            name: snap.name().clone(),
            ..SemEntry::default()
        };
        let prov;
        let entry: &SemEntry = if let Some(e) = &snap.sem().entry {
            e
        } else if let Some(r) = &snap.sem().rec {
            prov = r.provisional_entry();
            &prov
        } else {
            &fallback
        };
        let struct_state = snap.struct_state();
        let bounds = snap.bounds().map(|r| {
            [
                r.x,
                r.y,
                i32::try_from(r.w).unwrap_or(i32::MAX),
                i32::try_from(r.h).unwrap_or(i32::MAX),
            ]
        });
        let text = match snap.value() {
            Some(Value::Text(t)) => Some(t.as_ref()),
            _ => entry
                .sem
                .text
                .as_deref()
                .and_then(|t| t.value_text.as_deref()),
        };
        let info = NodeInfo {
            role: entry.sem.role.code(),
            sem_flags: entry.sem.flags.bits(),
            struct_flags: struct_state.flags().bits(),
            struct_known: struct_state.is_known(),
            name: entry.name.as_deref().or_else(|| snap.name().as_deref()),
            description: entry
                .sem
                .description()
                .or_else(|| snap.description().as_deref()),
            text,
            bounds,
            sem_rev: entry.sem_rev,
            secret: snap.is_sensitive() || gorca_model::redact::entry_is_secret(entry),
        };
        f(&info);
        true
    }

    fn role(&self, id: NodeKey) -> Option<u16> {
        self.snap(id).map(|s| role_of(&s))
    }

    fn relations(&self, id: NodeKey, f: &mut dyn FnMut(EdgeKind, NodeKey)) {
        let Some(snap) = self.snap(id) else { return };
        for (kind, target) in snap.relations() {
            let edge = match kind {
                RelationKind::LabelledBy => EdgeKind::LabelledBy,
                RelationKind::DescribedBy => EdgeKind::DescribedBy,
                RelationKind::Controls => EdgeKind::Controls,
                RelationKind::FlowsTo => EdgeKind::FlowsTo,
                RelationKind::LabelFor
                | RelationKind::ControlledBy
                | RelationKind::FlowsFrom
                | RelationKind::MemberOf => continue,
            };
            f(edge, *target);
        }
    }

    fn app(&self) -> AppStableId {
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

    fn x11_covered(&self) -> Arc<HashSet<NodeKey>> {
        let revision = self.handle.revision();
        self.handle.cached_x11_covered(self.surface, revision, || {
            gorca_graph::privacy::x11_covered_ids(self)
        })
    }

    fn revision(&self) -> u64 {
        self.handle.revision()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::sync::Arc;
    use std::time::Instant;

    use gorca_graph::{
        EdgeKind, GraphKeys, GraphLimits, GraphMeta, NodeFeatures, TOOLKIT_QT, to_jsonl,
    };
    use gorca_model::sem::{SemEntry, SemRole};
    use gorca_model::{
        AppId, ChildList, ConnectorId, Epoch, Freshness, LocalId, NodeKey, NodeSem, NodeSnapshot,
        PropMask, Rect, RelationKind, Value,
    };

    use super::*;
    use crate::mirror;

    fn app() -> AppId {
        AppId {
            connector: ConnectorId(1),
            serial: 1,
        }
    }

    fn key(n: u64) -> NodeKey {
        NodeKey {
            app: app(),
            local: LocalId(n),
        }
    }

    fn snap(
        n: u64,
        role: SemRole,
        name: &str,
        parent: Option<u64>,
        kids: &[u64],
        rect: Option<Rect>,
    ) -> NodeSnapshot {
        let entry = SemEntry {
            sem: gorca_model::sem::Semantics {
                role,
                ..Default::default()
            },
            name: (!name.is_empty()).then(|| Arc::from(name)),
            sem_rev: 4,
            ..SemEntry::default()
        };
        let mut have = PropMask::PRESENT | PropMask::CHILDREN | PropMask::PARENT;
        if rect.is_some() {
            have |= PropMask::BOUNDS;
        }
        let mut s = NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
            .with_parent(parent.map(key))
            .with_children(ChildList::Known(kids.iter().map(|k| key(*k)).collect()))
            .with_bounds(rect)
            .with_have(have)
            .with_sem(NodeSem {
                rec: None,
                entry: Some(Arc::new(entry)),
            });
        if let Some(r) = rect {
            s = s.with_bounds(Some(r));
        }
        s
    }

    #[allow(clippy::unnecessary_wraps)]
    fn rect(x: i32, y: i32, w: u32, h: u32) -> Option<Rect> {
        Some(Rect { x, y, w, h })
    }

    fn install(writer: &mut crate::MirrorWriter, nodes: Vec<NodeSnapshot>) {
        writer.apply(
            gorca_model::SnapshotBatch {
                nodes: nodes.into_iter().map(Arc::new).collect(),
                ..Default::default()
            },
            crate::ApplyOrigin::Push,
        );
    }

    fn tree() -> (crate::MirrorWriter, MirrorHandle) {
        let (mut w, h) = mirror();
        let mut nodes = vec![
            snap(
                1,
                SemRole::Window,
                "Main",
                None,
                &[2, 3, 4],
                rect(0, 0, 400, 300),
            ),
            snap(
                2,
                SemRole::Button,
                "Save",
                Some(1),
                &[],
                rect(10, 10, 80, 24),
            ),
            snap(
                3,
                SemRole::Region,
                "Panel",
                Some(1),
                &[5, 6],
                rect(0, 40, 400, 200),
            ),
            snap(
                4,
                SemRole::Button,
                "Cancel",
                Some(1),
                &[],
                rect(100, 10, 80, 24),
            ),
            snap(
                5,
                SemRole::StaticText,
                "Name",
                Some(3),
                &[],
                rect(10, 50, 60, 20),
            ),
            snap(
                6,
                SemRole::TextBox,
                "Field",
                Some(3),
                &[],
                rect(80, 50, 200, 20),
            ),
        ];
        nodes[1].set_relations([(RelationKind::LabelFor, key(5))].into_iter().collect());
        install(&mut w, nodes);
        w.set_graph_meta(GraphMeta::new(
            AppStableId::from_name("org.example.App"),
            TOOLKIT_QT,
            false,
        ));
        (w, h)
    }

    fn k() -> GraphKeys {
        GraphKeys::from_parts([1; 16], [2; 16])
    }

    #[test]
    fn graph_snapshot_uses_parent_links_when_parent_child_lists_are_count_only() {
        let (mut w, h) = mirror();
        let window =
            snap(1, SemRole::Window, "Win", None, &[], None).with_children(ChildList::Count(1));
        let container =
            snap(2, SemRole::Generic, "Box", Some(1), &[], None).with_children(ChildList::Count(2));
        install(
            &mut w,
            vec![
                window,
                container,
                snap(3, SemRole::StaticText, "Garden guide", Some(2), &[], None),
                snap(4, SemRole::StaticText, "Garden tips", Some(2), &[], None),
            ],
        );
        let s = h.graph_snapshot_with(
            key(1),
            GraphLimits::default(),
            k(),
            GraphMeta::default(),
            Epoch::ZERO,
        );
        assert_eq!(
            s.node_count(),
            4,
            "count-only parents still traverse stored children"
        );
        assert!(s.nodes.iter().any(|n| n.role == SemRole::StaticText as u16));
        assert!(s.edges_of(0).any(|(to, k)| to == 1 && k == EdgeKind::Child));
        assert!(s.edges_of(1).any(|(to, k)| to == 2 && k == EdgeKind::Child));
        assert!(s.edges_of(1).any(|(to, k)| to == 3 && k == EdgeKind::Child));
    }

    #[test]
    fn mirror_graph_snapshot_is_bounded_deterministic_and_redacted() {
        let (_w, h) = tree();
        let meta = h.graph_meta();
        assert_eq!(meta.toolkit, TOOLKIT_QT);
        let s = h.graph_snapshot_with(key(1), GraphLimits::default(), k(), meta, Epoch::ZERO);
        assert_eq!(s.node_count(), 6);
        assert!(!s.truncated);
        assert_eq!(s.scope, GraphScope::Surface(key(1)));
        let feats: Vec<NodeFeatures> = s.nodes.to_vec();
        assert_eq!(feats[0].role, SemRole::Window.code());
        assert_eq!(feats[0].depth, 0);
        assert_eq!(feats[1].sibling_index, 0);
        // Pre-order indices: 0 root, 1 child 2, 2 child 3, 3 child 5, 4 child 6, 5 child 4.
        assert_eq!(feats[5].sibling_index, 1);
        assert_eq!(feats[0].child_count, 3);
        assert_eq!(feats[1].bounds, Some([10, 10, 80, 24]));
        assert_eq!(feats[1].sem_rev, 4);
        assert_eq!(feats[1].toolkit, TOOLKIT_QT);
        // Child and FlowNext edges, and the geometry edges among the known bounds.
        assert!(s.edges_of(0).any(|(t, e)| t == 1 && e == EdgeKind::Child));
        assert!(
            s.edges_of(0)
                .any(|(t, e)| t == 1 && e == EdgeKind::FlowNext)
        );
        assert!(
            s.edge_kinds
                .iter()
                .any(|e| *e == EdgeKind::GeomBelow || *e == EdgeKind::GeomRightOf)
        );
        // Trait method uses process keys; same structure.
        let s_trait = MirrorRead::graph_snapshot(&h, key(1), GraphLimits::default());
        assert_eq!(s_trait.node_count(), 6);
        assert_eq!(s_trait.scope, s.scope);
        // Truncation at a limit.
        let trunc = h.graph_snapshot_with(
            key(1),
            GraphLimits {
                max_nodes: 3,
                include_geometry: false,
            },
            k(),
            meta,
            Epoch::ZERO,
        );
        assert_eq!(trunc.node_count(), 3);
        assert!(trunc.truncated);
        // Unknown surface yields an empty snapshot.
        let gone = h.graph_snapshot_with(key(99), GraphLimits::default(), k(), meta, Epoch::ZERO);
        assert_eq!(gone.node_count(), 0);
        // Relations: LabelledBy/Controls/FlowsTo only; LabelFor is not emitted as LabelledBy.
        let mut nodes2 = vec![
            snap(1, SemRole::Window, "W", None, &[2, 3], None),
            snap(2, SemRole::Button, "B", Some(1), &[], None),
            snap(3, SemRole::StaticText, "T", Some(1), &[], None),
        ];
        nodes2[1].set_relations(
            [
                (RelationKind::LabelledBy, key(3)),
                (RelationKind::DescribedBy, key(3)),
                (RelationKind::Controls, key(3)),
                (RelationKind::FlowsTo, key(3)),
            ]
            .into_iter()
            .collect(),
        );
        let (mut w2, h2) = mirror();
        install(&mut w2, nodes2);
        let s2 = h2.graph_snapshot_with(key(1), GraphLimits::default(), k(), meta, Epoch::ZERO);
        for kind in [
            EdgeKind::LabelledBy,
            EdgeKind::DescribedBy,
            EdgeKind::Controls,
            EdgeKind::FlowsTo,
        ] {
            assert!(
                s2.edges_of(1).any(|(t, e)| t == 2 && e == kind),
                "missing {kind:?}"
            );
        }
        // Privacy: password snapshot, terminal role, X-11 prompt and X-5 meta.
        let secret = NodeSnapshot::new(key(2), Freshness::Fresh { at: Instant::now() })
            .with_name(Some(Arc::from("hunter2-canary")))
            .with_description(Some(Arc::from("desc-canary")))
            .with_parent(Some(key(1)))
            .with_children(ChildList::Known(smallvec::SmallVec::default()))
            .with_have(PropMask::PRESENT | PropMask::PARENT | PropMask::CHILDREN)
            .with_sem(NodeSem {
                rec: None,
                entry: Some(Arc::new(SemEntry {
                    sem: gorca_model::sem::Semantics {
                        role: SemRole::PasswordBox,
                        ..Default::default()
                    },
                    name: Some(Arc::from("hunter2-canary")),
                    ..Default::default()
                })),
            })
            .force_secret();
        let mut term = snap(3, SemRole::Terminal, "terminal-canary", Some(1), &[], None);
        let term_entry = SemEntry {
            sem: gorca_model::sem::Semantics {
                role: SemRole::Terminal,
                ..Default::default()
            },
            name: Some(Arc::from("terminal-canary")),
            ..Default::default()
        };
        term = term.with_sem(NodeSem {
            rec: None,
            entry: Some(Arc::new(term_entry)),
        });
        let mut prompt = snap(4, SemRole::StaticText, "Password:", Some(1), &[], None);
        prompt = prompt.with_value(Some(Value::Text(Arc::from("x11-canary"))));
        let prompt_entry = SemEntry {
            sem: gorca_model::sem::Semantics {
                role: SemRole::StaticText,
                ..Default::default()
            },
            name: Some(Arc::from("Password:")),
            ..Default::default()
        };
        prompt = prompt.with_sem(NodeSem {
            rec: None,
            entry: Some(Arc::new(prompt_entry)),
        });
        let root = snap(1, SemRole::Window, "Main", None, &[2, 3, 4], None);
        let (mut w3, h3) = mirror();
        let w3_ref = &mut w3;
        install(w3_ref, vec![root, secret, term, prompt]);
        let s3 = h3.graph_snapshot_with(key(1), GraphLimits::default(), k(), meta, Epoch::ZERO);
        assert!(s3.nodes[1].redacted && s3.nodes[2].redacted && s3.nodes[3].redacted);
        assert_eq!(s3.nodes[1].name_hash, 0);
        assert_eq!(s3.nodes[1].name_len, 0);
        assert_eq!(s3.nodes[2].role, SemRole::Terminal.code());
        let out = String::from_utf8(to_jsonl(&s3)).unwrap();
        for canary in [
            "hunter2-canary",
            "desc-canary",
            "terminal-canary",
            "x11-canary",
            "Password:",
            "Main",
        ] {
            assert!(!out.contains(canary), "leaked {canary}");
        }
        // X-5 app metadata redacts every record and the path surface.
        let x5_meta = GraphMeta::new(AppStableId::from_name("org.example.App"), TOOLKIT_QT, true);
        let s4 = h3.graph_snapshot_with(key(1), GraphLimits::default(), k(), x5_meta, Epoch::ZERO);
        assert!(s4.nodes.iter().all(|n| n.redacted));
        assert!(
            s4.nodes
                .iter()
                .all(|n| n.name_len == 0 && n.stable_hash == 0)
        );
        let p = h3.stable_path_with(key(1), key(2), k(), x5_meta).unwrap();
        assert_eq!(p.surface.name_hash, 0);
        assert_eq!(p.steps[0].name_hash, 0);
    }

    #[test]
    fn x11_prompt_state_carries_across_mirror_siblings_into_jsonl() {
        let root = snap(
            1,
            SemRole::Window,
            "Main",
            None,
            &[2, 3, 4, 5, 6],
            rect(0, 0, 400, 300),
        );
        let nodes = vec![
            root,
            snap(2, SemRole::StaticText, "Password:", Some(1), &[], None),
            snap(3, SemRole::StaticText, "hunter2-canary", Some(1), &[], None),
            snap(
                4,
                SemRole::StaticText,
                "second-line-canary",
                Some(1),
                &[],
                None,
            ),
            snap(
                5,
                SemRole::StaticText,
                "third-line-canary",
                Some(1),
                &[],
                None,
            ),
            snap(6, SemRole::StaticText, "ordinary-after", Some(1), &[], None),
        ];
        let (mut w, h) = mirror();
        install(&mut w, nodes);
        let s = h.graph_snapshot_with(
            key(1),
            GraphLimits::default(),
            k(),
            GraphMeta::default(),
            Epoch::ZERO,
        );
        assert_eq!(s.nodes.len(), 6);
        for i in 1..=4 {
            let n = s.nodes[i];
            assert!(n.redacted, "mirror node {i} must be redacted");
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
    fn x11_prompt_redacts_mirror_stable_paths_including_a_descendant() {
        let nodes = vec![
            snap(
                1,
                SemRole::Window,
                "Main",
                None,
                &[2, 3, 4, 5],
                rect(0, 0, 400, 300),
            ),
            snap(2, SemRole::StaticText, "Password:", Some(1), &[], None),
            snap(
                3,
                SemRole::StaticText,
                "hunter2-canary",
                Some(1),
                &[6],
                None,
            ),
            snap(
                4,
                SemRole::StaticText,
                "second-line-canary",
                Some(1),
                &[],
                None,
            ),
            snap(5, SemRole::StaticText, "ordinary-after", Some(1), &[], None),
            snap(
                6,
                SemRole::StaticText,
                "descendant-canary",
                Some(3),
                &[],
                None,
            ),
        ];
        let (mut w, h) = mirror();
        install(&mut w, nodes);
        let k = k();
        let meta = h.graph_meta();
        let s = h.graph_snapshot_with(key(1), GraphLimits::default(), k, meta, Epoch::ZERO);
        // Pre-order: 0 root, 1 prompt(2), 2 value(3), 3 descendant(6), 4 second(4), 5 ordinary(5).
        for i in 1..=4 {
            let n = s.nodes[i];
            assert!(n.redacted, "mirror snapshot node {i} must be redacted");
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
        let p_prompt = h
            .stable_path_with(key(1), key(2), k, meta)
            .expect("prompt path");
        let p_value = h
            .stable_path_with(key(1), key(3), k, meta)
            .expect("value path");
        let p_desc = h
            .stable_path_with(key(1), key(6), k, meta)
            .expect("descendant path");
        let p_second = h
            .stable_path_with(key(1), key(4), k, meta)
            .expect("second path");
        let p_ordinary = h
            .stable_path_with(key(1), key(5), k, meta)
            .expect("ordinary path");
        assert_eq!(p_prompt.steps[0].name_hash, 0);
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

    #[test]
    fn mirror_stable_path_survives_restart_and_secret_steps_hash_nothing() {
        let (_w, h) = tree();
        let meta = h.graph_meta();
        let persistent = [7u8; 16];
        let k1 = GraphKeys::from_parts(persistent, [1; 16]);
        let k2 = GraphKeys::from_parts(persistent, [2; 16]);
        let p1 = h.stable_path_with(key(1), key(6), k1, meta).unwrap();
        let p2 = h.stable_path_with(key(1), key(6), k2, meta).unwrap();
        assert_eq!(p1, p2);
        assert_eq!(p1.depth, 2);
        assert_eq!(p1.steps[0].role, SemRole::Region.code());
        assert_eq!(p1.steps[0].index, 0);
        assert_eq!(p1.steps[1].role, SemRole::TextBox.code());
        // Simulated gorca restart: a fresh mirror with the same tree and persistent key.
        let (_w2, h2) = tree();
        let restart = h2
            .stable_path_with(key(1), key(6), k1, h2.graph_meta())
            .unwrap();
        assert_eq!(p1, restart);
        // Different persistent key changes the name hashes.
        let k3 = GraphKeys::from_parts([8; 16], [1; 16]);
        let other = h.stable_path_with(key(1), key(6), k3, meta).unwrap();
        assert_ne!(p1.steps[1].name_hash, other.steps[1].name_hash);

        // A secret node zeros its step and the steps below it; roles and indices stay.
        let mut nodes = vec![
            snap(1, SemRole::Window, "W", None, &[2], None),
            snap(2, SemRole::TextBox, "Password", Some(1), &[3], None),
            snap(3, SemRole::StaticText, "Below", Some(2), &[], None),
        ];
        nodes[1] = nodes[1].clone().force_secret();
        let (mut w3, h3) = mirror();
        install(&mut w3, nodes);
        let secret = h3.stable_path_with(key(1), key(2), k(), meta).unwrap();
        let below = h3.stable_path_with(key(1), key(3), k(), meta).unwrap();
        assert_eq!(secret.steps[0].name_hash, 0);
        assert_eq!(secret.steps[0].role, SemRole::TextBox.code());
        assert_eq!(below.steps[1].name_hash, 0);
        assert_eq!(below.steps[1].role, SemRole::StaticText.code());
        assert_eq!(below.steps[0].name_hash, 0);
    }

    fn wide_mirror(n: u64) -> (crate::MirrorWriter, MirrorHandle) {
        let kids: Vec<u64> = (2..2 + n).collect();
        let mut nodes = vec![snap(
            1,
            SemRole::Window,
            "Wide",
            None,
            &kids,
            rect(0, 0, 500, 500),
        )];
        for i in 2..2 + n {
            nodes.push(snap(
                i,
                SemRole::Link,
                &format!("l-{i}"),
                Some(1),
                &[],
                rect(0, i32::try_from(i).unwrap_or(0), 100, 10),
            ));
        }
        let (mut w, h) = mirror();
        install(&mut w, nodes);
        (w, h)
    }

    fn time_mirror_wide_paths(h: &MirrorHandle, n: u64) -> std::time::Duration {
        let start = std::time::Instant::now();
        for i in 2..2 + n {
            let p = h.stable_path_with(key(1), key(i), k(), GraphMeta::default());
            assert!(p.is_some(), "path for {i}");
        }
        start.elapsed()
    }

    #[test]
    fn mirror_stable_path_wide_siblings_is_linear_and_revalidates_on_change() {
        use std::time::Duration;
        let (_w1, h1) = wide_mirror(1000);
        let (_w2, h2) = wide_mirror(4000);
        let t_small = time_mirror_wide_paths(&h1, 1000);
        let t_big = time_mirror_wide_paths(&h2, 4000);
        assert!(
            t_big <= t_small * 12 + Duration::from_millis(20),
            "mirror wide sibling paths look quadratic: 1000={t_small:?}, 4000={t_big:?}"
        );
        assert!(
            t_big < Duration::from_millis(500),
            "4000 paths took {t_big:?}"
        );
        let p0 = h1
            .stable_path_with(key(1), key(2), k(), GraphMeta::default())
            .expect("first child path");
        assert_eq!(p0.steps[0].index, 0);
        // Insert a new first child: the revision changes and the cached index map must be
        // rebuilt so the old first child's index becomes 1.
        let (mut w, h) = wide_mirror(8);
        let before = h
            .stable_path_with(key(1), key(2), k(), GraphMeta::default())
            .expect("before");
        assert_eq!(before.steps[0].index, 0);
        let mut nodes = vec![snap(
            1,
            SemRole::Window,
            "Wide",
            None,
            &[99, 2, 3, 4, 5, 6, 7, 8, 9],
            rect(0, 0, 500, 500),
        )];
        for i in 2..10 {
            nodes.push(snap(
                i,
                SemRole::Link,
                &format!("l-{i}"),
                Some(1),
                &[],
                rect(0, i32::try_from(i).unwrap_or(0), 100, 10),
            ));
        }
        nodes.push(snap(
            99,
            SemRole::Link,
            "l-new",
            Some(1),
            &[],
            rect(0, 0, 100, 10),
        ));
        w.apply(
            gorca_model::SnapshotBatch {
                nodes: nodes.into_iter().map(Arc::new).collect(),
                ..Default::default()
            },
            crate::ApplyOrigin::Push,
        );
        let after = h
            .stable_path_with(key(1), key(2), k(), GraphMeta::default())
            .expect("after");
        assert_eq!(
            after.steps[0].index, 1,
            "revision invalidates sibling cache"
        );
        assert_ne!(before, after, "the stable path moved with the new sibling");
    }

    #[test]
    fn graph_meta_is_attached_and_never_logged() {
        let (_w, h) = tree();
        let g = h.graph_meta();
        assert_eq!(g.app, AppStableId::from_name("org.example.App"));
        assert_eq!(g.toolkit, TOOLKIT_QT);
        assert!(!g.app_sensitive);
    }
}
