// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only graph snapshot views over the Reader's live directory and document mirrors
//! (GV-3). Every builder runs over already-materialized snapshots on the caller's thread; no
//! Reader navigation path calls one.

use std::sync::Arc;
use std::time::Instant;

use gorca_graph::{EdgeKind, GraphKeys, GraphLimits, GraphScope, GraphSnapshot};
use gorca_mirror::MirrorRead;
use gorca_model::NodeKey;

use super::Reader;
use super::cursor::ReviewNode;
use super::desktop::surfaces;
use crate::directory::MirrorDirectory;

/// Join the current surface snapshots in deterministic desktop order into one `Desktop` scope
/// snapshot. Each surface is built with the remaining node budget; missing surfaces are skipped.
pub(crate) fn desktop_snapshot(
    dir: &MirrorDirectory,
    limits: GraphLimits,
    keys: GraphKeys,
    epoch: gorca_model::Epoch,
) -> GraphSnapshot {
    desktop_snapshot_with_ids(dir, limits, keys, epoch).0
}

/// [`desktop_snapshot`] plus the native node aligned with each snapshot node.
pub(crate) fn desktop_snapshot_with_ids(
    dir: &MirrorDirectory,
    limits: GraphLimits,
    keys: GraphKeys,
    epoch: gorca_model::Epoch,
) -> (GraphSnapshot, Arc<[ReviewNode]>) {
    let parts = desktop_parts(dir);
    let (snapshot, refs) = desktop_snapshot_from_parts(&parts, limits, keys, epoch);
    (
        snapshot,
        refs.into_iter()
            .map(|(_, node)| node)
            .collect::<Vec<_>>()
            .into(),
    )
}

/// Current surfaces with their mirror handles in deterministic desktop order (bounded by
/// [`surfaces`]).
pub(crate) fn desktop_parts(dir: &MirrorDirectory) -> Vec<(NodeKey, gorca_mirror::MirrorHandle)> {
    let mut out = Vec::new();
    for surface in surfaces(dir) {
        if let Some(handle) = dir.handle(surface.app) {
            out.push((surface, handle));
        }
    }
    out
}

/// Join the supplied surface handles into a Desktop snapshot. Returns per-node `(surface root,
/// ReviewNode::Node(node))` aligned with `snapshot.nodes`.
pub(crate) fn desktop_snapshot_from_parts(
    parts: &[(gorca_model::NodeKey, gorca_mirror::MirrorHandle)],
    limits: GraphLimits,
    keys: GraphKeys,
    epoch: gorca_model::Epoch,
) -> (GraphSnapshot, Vec<(gorca_model::NodeKey, ReviewNode)>) {
    let mut node_refs: Vec<(gorca_model::NodeKey, ReviewNode)> = Vec::new();
    let mut nodes: Vec<gorca_graph::NodeFeatures> = Vec::new();
    let mut edges: Vec<(u32, u32, EdgeKind)> = Vec::new();
    let mut truncated = false;
    let mut revision = 0u64;
    let mut prev_last: Option<u32> = None;
    let max_nodes = limits.max_nodes;
    let mut remaining = max_nodes;
    for (surface, handle) in parts {
        let surface = *surface;
        if !matches!(handle.get(surface), gorca_model::Lookup::Hit(_)) {
            continue;
        }
        if remaining == 0 {
            truncated = true;
            break;
        }
        let (sub, sub_ids) = handle.graph_snapshot_with_ids(
            surface,
            GraphLimits {
                max_nodes: remaining,
                include_geometry: limits.include_geometry,
            },
            keys,
            handle.graph_meta(),
            epoch,
        );
        if sub.node_count() == 0 {
            continue;
        }
        let base = u32::try_from(nodes.len()).unwrap_or(u32::MAX - 1);
        revision = revision.max(sub.revision);
        for (i, &n) in sub.nodes.iter().enumerate() {
            nodes.push(n);
            if let Some(&id) = sub_ids.get(i) {
                node_refs.push((surface, ReviewNode::Node(id)));
            } else {
                node_refs.push((surface, ReviewNode::Desktop));
            }
        }
        let first = base;
        if let Some(prev) = prev_last {
            edges.push((prev, first, EdgeKind::FlowNext));
        }
        for from in 0..sub.node_count() {
            let f = u32::try_from(from).unwrap_or(u32::MAX - 1);
            for (to, kind) in sub.edges_of(f) {
                edges.push((base + f, base + to, kind));
            }
        }
        prev_last = Some(base + u32::try_from(sub.node_count() - 1).unwrap_or(0));
        if sub.truncated {
            truncated = true;
            break;
        }
        remaining = remaining.saturating_sub(sub.node_count());
    }
    let (edge_offsets, edge_targets, edge_kinds) = csr(&nodes, edges);
    (
        GraphSnapshot {
            scope: GraphScope::Desktop,
            built_at: Instant::now(),
            epoch,
            revision,
            nodes: Arc::from(nodes),
            edge_offsets: Arc::from(edge_offsets),
            edge_targets: Arc::from(edge_targets),
            edge_kinds: Arc::from(edge_kinds),
            truncated,
        },
        node_refs,
    )
}

fn csr(
    nodes: &[gorca_graph::NodeFeatures],
    mut edges: Vec<(u32, u32, EdgeKind)>,
) -> (Vec<u32>, Vec<u32>, Vec<EdgeKind>) {
    edges.retain(|(f, t, _)| (*f as usize) < nodes.len() && (*t as usize) < nodes.len());
    edges.sort_unstable_by_key(|(f, t, k)| (*f, *t, k.ordinal()));
    edges.dedup();
    let mut offsets = Vec::with_capacity(nodes.len() + 1);
    let mut targets = Vec::with_capacity(edges.len());
    let mut kinds = Vec::with_capacity(edges.len());
    let mut at = 0usize;
    for i in 0..nodes.len() {
        offsets.push(u32::try_from(targets.len()).unwrap_or(u32::MAX));
        let from = u32::try_from(i).unwrap_or(u32::MAX - 1);
        while at < edges.len() && edges[at].0 == from {
            targets.push(edges[at].1);
            kinds.push(edges[at].2);
            at += 1;
        }
    }
    offsets.push(u32::try_from(targets.len()).unwrap_or(u32::MAX));
    (offsets, targets, kinds)
}

impl Reader {
    /// Read-only graph snapshot of a surface, a document or the desktop scope (GV-3). This is an
    /// explicit debug/feature call, never part of a key-press path; it runs on the caller's
    /// thread with the process keys.
    pub fn graph_snapshot(&self, scope: GraphScope, limits: GraphLimits) -> GraphSnapshot {
        self.graph_snapshot_with_keys(scope, limits, GraphKeys::process_keys())
    }

    /// [`Reader::graph_snapshot`] with explicit keys (tests, debug CLI).
    pub fn graph_snapshot_with_keys(
        &self,
        scope: GraphScope,
        limits: GraphLimits,
        keys: GraphKeys,
    ) -> GraphSnapshot {
        let epoch = self.epoch.current();
        match scope {
            GraphScope::Surface(surface) => {
                let Some(handle) = self.dir.handle(surface.app) else {
                    return empty_snapshot(scope, epoch);
                };
                handle.graph_snapshot_with(surface, limits, keys, handle.graph_meta(), epoch)
            }
            GraphScope::Document(doc) => {
                let Some(web) = self.web.as_ref() else {
                    return empty_snapshot(scope, epoch);
                };
                let Some(h) = web.docs.get(doc) else {
                    return empty_snapshot(scope, epoch);
                };
                let meta = self
                    .dir
                    .handle(h.app)
                    .map(|m| m.graph_meta())
                    .unwrap_or_default();
                h.read
                    .with(|d| d.graph_snapshot_for(doc, meta, limits, keys, epoch))
            }
            GraphScope::Desktop => desktop_snapshot(&self.dir, limits, keys, epoch),
        }
    }
}

fn empty_snapshot(scope: GraphScope, epoch: gorca_model::Epoch) -> GraphSnapshot {
    GraphSnapshot {
        scope,
        built_at: Instant::now(),
        epoch,
        revision: 0,
        nodes: Arc::from(Vec::new()),
        edge_offsets: Arc::from(vec![0u32]),
        edge_targets: Arc::from(Vec::new()),
        edge_kinds: Arc::from(Vec::new()),
        truncated: false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use gorca_graph::{EdgeKind, GraphKeys, GraphLimits, GraphScope, TOOLKIT_GTK};
    use gorca_mirror::{ApplyOrigin, mirror};
    use gorca_model::sem::{SemEntry, SemRole, Semantics};
    use gorca_model::{
        AppId, ChildList, ConnectorId, Freshness, LocalId, NodeKey, NodeSem, NodeSnapshot,
        PropMask, Rect, SnapshotBatch,
    };
    use gorca_rt::EpochCell;

    use crate::directory::MirrorDirectory;
    use crate::mode::ModeKeys;
    use crate::reader::Reader;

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
    ) -> Arc<NodeSnapshot> {
        let mut have = PropMask::PRESENT | PropMask::CHILDREN | PropMask::PARENT;
        if rect.is_some() {
            have |= PropMask::BOUNDS;
        }
        let entry = Arc::new(SemEntry {
            sem: Semantics {
                role,
                ..Default::default()
            },
            name: (!name.is_empty()).then(|| Arc::from(name)),
            ..Default::default()
        });
        Arc::new(
            NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
                .with_name((!name.is_empty()).then(|| Arc::from(name)))
                .with_parent(parent.map(key))
                .with_children(ChildList::Known(kids.iter().map(|k| key(*k)).collect()))
                .with_bounds(rect)
                .with_have(have)
                .with_sem(NodeSem {
                    rec: None,
                    entry: Some(entry),
                }),
        )
    }

    fn fixture() -> (Reader, gorca_mirror::MirrorWriter) {
        let epoch = Arc::new(EpochCell::new());
        let dir = Arc::new(MirrorDirectory::new());
        let (mut writer, handle) = mirror();
        dir.insert(app(), &handle);
        dir.set_root(app(), Some(key(1)));
        writer.set_graph_meta(gorca_graph::GraphMeta::new(
            gorca_graph::AppStableId::from_name("org.example.App"),
            TOOLKIT_GTK,
            false,
        ));
        writer.apply(
            SnapshotBatch {
                nodes: vec![
                    snap(1, SemRole::Application, "Apps", None, &[2, 3], None),
                    snap(
                        2,
                        SemRole::Window,
                        "One",
                        Some(1),
                        &[4],
                        Some(Rect {
                            x: 0,
                            y: 0,
                            w: 200,
                            h: 100,
                        }),
                    ),
                    snap(
                        3,
                        SemRole::Window,
                        "Two",
                        Some(1),
                        &[5],
                        Some(Rect {
                            x: 200,
                            y: 0,
                            w: 200,
                            h: 100,
                        }),
                    ),
                    snap(
                        4,
                        SemRole::StaticText,
                        "Alpha",
                        Some(2),
                        &[],
                        Some(Rect {
                            x: 10,
                            y: 10,
                            w: 80,
                            h: 20,
                        }),
                    ),
                    snap(
                        5,
                        SemRole::Button,
                        "Beta",
                        Some(3),
                        &[],
                        Some(Rect {
                            x: 210,
                            y: 40,
                            w: 80,
                            h: 20,
                        }),
                    ),
                ],
                ..Default::default()
            },
            ApplyOrigin::Push,
        );
        let reader = Reader::new(epoch, dir, ModeKeys::default());
        (reader, writer)
    }

    #[test]
    fn desktop_scope_joins_surfaces_deterministically_with_flow_edges_and_bounds() {
        let (reader, _writer) = fixture();
        let keys = GraphKeys::from_parts([5; 16], [6; 16]);
        let s = reader.graph_snapshot_with_keys(GraphScope::Desktop, GraphLimits::default(), keys);
        assert_eq!(s.scope, GraphScope::Desktop);
        assert_eq!(
            s.node_count(),
            4,
            "windows and their children, not the app root"
        );
        assert_eq!(s.nodes[0].role, SemRole::Window.code());
        assert_eq!(s.nodes[1].role, SemRole::StaticText.code());
        assert_eq!(s.nodes[2].role, SemRole::Window.code());
        assert_eq!(s.nodes[3].role, SemRole::Button.code());
        assert!(s.edges_of(0).any(|(t, k)| t == 1 && k == EdgeKind::Child));
        assert!(
            s.edges_of(0)
                .any(|(t, k)| t == 1 && k == EdgeKind::FlowNext)
        );
        // Cross-surface pre-order successor: last node of surface 2 -> root of surface 3.
        assert!(
            s.edges_of(1)
                .any(|(t, k)| t == 2 && k == EdgeKind::FlowNext)
        );
        assert!(s.edges_of(2).any(|(t, k)| t == 3 && k == EdgeKind::Child));
        assert!(s.nodes[1].bounds.is_some());
        // Geometry is bounded to each surface and uses mirror bounds.
        assert!(
            s.edge_kinds
                .iter()
                .any(|k| *k == EdgeKind::GeomBelow || *k == EdgeKind::GeomRightOf)
        );
        // Deterministic byte-equal output ignores built_at.
        let s2 = reader.graph_snapshot_with_keys(GraphScope::Desktop, GraphLimits::default(), keys);
        assert!(s.same_content(&s2));
        assert_eq!(gorca_graph::to_jsonl(&s), gorca_graph::to_jsonl(&s2));
        // Deterministic truncation.
        let lim = GraphLimits {
            max_nodes: 3,
            include_geometry: false,
        };
        let t1 = reader.graph_snapshot_with_keys(GraphScope::Desktop, lim, keys);
        let t2 = reader.graph_snapshot_with_keys(GraphScope::Desktop, lim, keys);
        assert_eq!(t1.node_count(), 3);
        assert!(t1.truncated);
        assert!(t1.same_content(&t2));
        // An exact-limit snapshot that consumed every live surface is complete, not truncated.
        let exact = reader.graph_snapshot_with_keys(
            GraphScope::Desktop,
            GraphLimits {
                max_nodes: 4,
                include_geometry: false,
            },
            keys,
        );
        assert_eq!(exact.node_count(), 4);
        assert!(!exact.truncated);
        // Empty unknown surface/document are empty but tagged.
        let empty = reader.graph_snapshot_with_keys(
            GraphScope::Surface(key(99)),
            GraphLimits::default(),
            keys,
        );
        assert_eq!(empty.scope, GraphScope::Surface(key(99)));
        assert_eq!(empty.node_count(), 0);
        assert_eq!(empty.edge_offsets.len(), 1);
    }
}
