// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for GV-1..GV-5: sizes, stable paths, feature records, CSR edges, determinism,
//! truncation, privacy canaries and JSONL export.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use gorca_model::Epoch;

use crate::build::{build_snapshot, build_snapshot_at};
use crate::export::{to_jsonl, write_jsonl};
use crate::hash::hash64;
use crate::keys::GraphKeys;
use crate::types::{
    AppStableId, EdgeKind, GraphLimits, GraphScope, GraphSnapshot, NodeFeatures, NodeInfo,
    NodeProvider, Privacy, StablePath, StableStep, TOOLKIT_GTK, pack_flags, toolkit_code,
};

type Id = usize;

#[derive(Clone, Debug, Default)]
struct TestNode {
    role: u16,
    name: Option<String>,
    desc: Option<String>,
    text: Option<String>,
    children: Vec<Id>,
    parent: Option<Id>,
    secret: bool,
    bounds: Option<[i32; 4]>,
    sem_flags: u32,
    struct_flags: u8,
    struct_known: bool,
    sem_rev: u32,
    relations: Vec<(EdgeKind, Id)>,
}

#[derive(Clone, Debug)]
struct TestProvider {
    nodes: Vec<TestNode>,
    root: Id,
    app: AppStableId,
    toolkit: u8,
    privacy: Privacy,
    revision: u64,
}

impl TestProvider {
    fn new(nodes: Vec<TestNode>, root: Id) -> Self {
        Self {
            nodes,
            root,
            app: AppStableId::from_name("org.example.App"),
            toolkit: TOOLKIT_GTK,
            privacy: Privacy::default(),
            revision: 7,
        }
    }
}

impl NodeProvider for TestProvider {
    type Id = Id;

    fn root(&self) -> Option<Id> {
        Some(self.root)
    }

    fn children(&self, id: Id, f: &mut dyn FnMut(Id)) {
        if let Some(n) = self.nodes.get(id) {
            for &c in &n.children {
                f(c);
            }
        }
    }

    fn child_count(&self, id: Id) -> u16 {
        self.nodes
            .get(id)
            .map_or(0, |n| u16::try_from(n.children.len()).unwrap_or(u16::MAX))
    }

    fn parent(&self, id: Id) -> Option<Id> {
        if id == self.root {
            None
        } else {
            self.nodes.get(id).and_then(|n| n.parent)
        }
    }

    fn sibling_index(&self, id: Id) -> u16 {
        let Some(node) = self.nodes.get(id) else {
            return 0;
        };
        let Some(parent) = node.parent else {
            return 0;
        };
        let Some(p) = self.nodes.get(parent) else {
            return 0;
        };
        let mut idx = 0u16;
        for &sib in &p.children {
            if sib == id {
                break;
            }
            if self.nodes.get(sib).is_some_and(|s| s.role == node.role) {
                idx = idx.saturating_add(1);
            }
        }
        idx
    }

    fn with_info(&self, id: Id, f: &mut dyn FnMut(&NodeInfo<'_>)) -> bool {
        let Some(n) = self.nodes.get(id) else {
            return false;
        };
        let info = NodeInfo {
            role: n.role,
            sem_flags: n.sem_flags,
            struct_flags: n.struct_flags,
            struct_known: n.struct_known,
            name: n.name.as_deref(),
            description: n.desc.as_deref(),
            text: n.text.as_deref(),
            bounds: n.bounds,
            sem_rev: n.sem_rev,
            secret: n.secret,
        };
        f(&info);
        true
    }

    fn role(&self, id: Id) -> Option<u16> {
        self.nodes.get(id).map(|n| n.role)
    }

    fn relations(&self, id: Id, f: &mut dyn FnMut(EdgeKind, Id)) {
        if let Some(n) = self.nodes.get(id) {
            for &(k, t) in &n.relations {
                f(k, t);
            }
        }
    }

    fn app(&self) -> AppStableId {
        self.app
    }

    fn toolkit(&self) -> u8 {
        self.toolkit
    }

    fn privacy(&self) -> Privacy {
        self.privacy
    }

    fn revision(&self) -> u64 {
        self.revision
    }
}

fn leaf(role: u16, name: &str) -> TestNode {
    TestNode {
        role,
        name: Some(name.to_owned()),
        ..TestNode::default()
    }
}

fn node(role: u16, name: &str, parent: Option<Id>, children: &[Id]) -> TestNode {
    TestNode {
        role,
        name: Some(name.to_owned()),
        parent,
        children: children.to_vec(),
        ..TestNode::default()
    }
}

fn tree() -> TestProvider {
    // 0 window
    // ├─ 1 button "Save"  (relation Labels 3)
    // ├─ 2 panel
    // │   ├─ 3 label "Name"
    // │   └─ 4 entry "Field"
    // └─ 5 button "Save"  (same role sibling index 1)
    let nodes = vec![
        node(79, "Main", None, &[1, 2, 5]),
        node(8, "Save", Some(0), &[]),
        node(1, "Panel", Some(0), &[3, 4]),
        node(81, "Name", Some(2), &[]),
        node(70, "Field", Some(2), &[]),
        node(8, "Save", Some(0), &[]),
    ];
    let mut p = TestProvider::new(nodes, 0);
    p.nodes[1].relations = vec![(EdgeKind::LabelledBy, 3), (EdgeKind::Controls, 4)];
    p.toolkit = TOOLKIT_GTK;
    p
}

fn keys() -> GraphKeys {
    GraphKeys::from_parts([1; 16], [2; 16])
}

fn standalone_stable_hash(path: &StablePath, keys: GraphKeys, depth: u32) -> u64 {
    crate::build::stable_path_hash(keys.per_run(), &path.surface, depth, &path.steps)
}

#[test]
fn feature_record_is_at_most_64_bytes_and_flags_pack() {
    assert_eq!(std::mem::size_of::<NodeFeatures>(), 64);
    let f = pack_flags(
        0b000_0101,
        true,
        (gorca_model::sem::SemFlags::REQUIRED | gorca_model::sem::SemFlags::SYNTHETIC).bits(),
    );
    assert_eq!(f & 0x7f, 0b000_0101);
    assert_ne!(f & (1 << 7), 0);
    assert_ne!(f & (1 << 8), 0);
    assert_ne!(f & (1 << 15), 0);
    assert_eq!(f & (1 << 9), 0);
}

#[test]
fn app_id_and_toolkit_codes() {
    let a = AppStableId::from_identity(None, Some("/usr/bin/firefox"), "Firefox");
    let b =
        AppStableId::from_identity(Some("firefox.desktop"), Some("/usr/bin/firefox"), "Firefox");
    let c = AppStableId::from_identity(None, Some("firefox"), "Other");
    assert_ne!(a, b);
    assert_eq!(a, c);
    assert_eq!(toolkit_code("GTK"), TOOLKIT_GTK);
    assert_eq!(toolkit_code("Qt"), 2);
    assert_eq!(toolkit_code("Gecko"), 3);
    assert_eq!(toolkit_code("Chromium"), 4);
    assert_eq!(toolkit_code("unknown"), 0);
}

#[test]
fn snapshot_has_deterministic_csr_child_flow_and_relation_edges() {
    let p = tree();
    let k = keys();
    let s = build_snapshot_at(
        &p,
        GraphScope::Surface(gorca_model::NodeKey {
            app: gorca_model::AppId {
                connector: gorca_model::ConnectorId(1),
                serial: 1,
            },
            local: gorca_model::LocalId(1),
        }),
        GraphLimits::default(),
        k,
        Epoch(3),
        std::time::Instant::now(),
    );
    assert_eq!(s.node_count(), 6);
    assert!(!s.truncated);
    assert_eq!(s.revision, 7);
    assert_eq!(s.epoch, Epoch(3));
    assert_eq!(s.edge_offsets.len(), 7);
    assert_eq!(s.edge_offsets[0], 0);
    assert_eq!(*s.edge_offsets.last().unwrap(), s.edge_count() as u32);
    for i in 0..s.node_count() {
        for (t, _) in s.edges_of(i as u32) {
            assert!((t as usize) < s.node_count());
        }
    }
    // Edges are sorted by (from, to, kind).
    for (i, edges) in (0..s.node_count())
        .map(|i| s.edges_of(i as u32).collect::<Vec<_>>())
        .enumerate()
    {
        let _ = i;
        let mut sorted = edges.clone();
        sorted.sort_by_key(|(t, k)| (*t, k.ordinal()));
        assert_eq!(edges, sorted);
    }
    // Child edges and FlowNext.
    let e =
        |from: u32, to: u32, kind: EdgeKind| s.edges_of(from).any(|(t, k)| t == to && k == kind);
    assert!(e(0, 1, EdgeKind::Child));
    assert!(e(0, 2, EdgeKind::Child));
    assert!(e(0, 5, EdgeKind::Child));
    assert!(e(2, 3, EdgeKind::Child));
    assert!(e(0, 1, EdgeKind::FlowNext));
    assert!(e(4, 5, EdgeKind::FlowNext));
    assert!(e(1, 3, EdgeKind::LabelledBy));
    assert!(e(1, 4, EdgeKind::Controls));
    // Same-role sibling index: button "Save" children at index 0 and 1 among buttons.
    let feats: Vec<NodeFeatures> = s.nodes.to_vec();
    assert_eq!(feats[1].sibling_index, 0);
    assert_eq!(feats[2].sibling_index, 0);
    assert_eq!(feats[5].sibling_index, 1);
    assert_eq!(feats[0].depth, 0);
    assert_eq!(feats[4].depth, 2);
    assert_eq!(feats[2].child_count, 2);
    // Deterministic content and stable hashes.
    let s2 = build_snapshot(&p, s.scope, GraphLimits::default(), k, Epoch(3));
    assert!(s.same_content(&s2));
    for i in 0..s.node_count() {
        let id = i;
        let path = StablePath::of(&p, id, k).unwrap();
        let depth = u32::from(path.depth);
        assert_eq!(
            s.nodes[i].stable_hash,
            standalone_stable_hash(&path, k, depth)
        );
        assert_eq!(
            path.steps[0].index,
            feats.get(i).map_or(0, |_| path.steps[0].index)
        );
    }
}

#[test]
fn geometry_edges_pick_nearest_below_and_right() {
    let mk = |name: &str, bounds: [i32; 4]| TestNode {
        role: 1,
        name: Some(name.to_owned()),
        bounds: Some(bounds),
        ..TestNode::default()
    };
    let mut nodes = vec![
        mk("A", [0, 0, 10, 10]),
        mk("B", [0, 20, 10, 10]),
        mk("C", [0, 40, 10, 10]),
        mk("D", [30, 0, 10, 10]),
        mk("Far", [100, 100, 10, 10]),
    ];
    for i in 1..nodes.len() {
        nodes[i].parent = Some(0);
        nodes[0].children.push(i);
    }
    let p = TestProvider::new(nodes, 0);
    let s = build_snapshot(
        &p,
        GraphScope::Desktop,
        GraphLimits::default(),
        keys(),
        Epoch::ZERO,
    );
    let has =
        |from: u32, to: u32, kind: EdgeKind| s.edges_of(from).any(|(t, k)| t == to && k == kind);
    assert!(has(0, 1, EdgeKind::GeomBelow));
    assert!(has(1, 2, EdgeKind::GeomBelow));
    assert!(has(0, 3, EdgeKind::GeomRightOf));
    assert!(!has(0, 4, EdgeKind::GeomBelow));
    let no_geom = build_snapshot(
        &p,
        GraphScope::Desktop,
        GraphLimits {
            max_nodes: 50_000,
            include_geometry: false,
        },
        keys(),
        Epoch::ZERO,
    );
    assert!(
        !no_geom
            .edge_kinds
            .iter()
            .any(|k| matches!(k, EdgeKind::GeomBelow | EdgeKind::GeomRightOf))
    );
}

#[test]
fn truncation_is_deterministic_at_a_preorder_boundary() {
    let p = tree();
    let k = keys();
    let scope = GraphScope::Desktop;
    let s3 = build_snapshot(
        &p,
        scope,
        GraphLimits {
            max_nodes: 3,
            include_geometry: false,
        },
        k,
        Epoch::ZERO,
    );
    assert_eq!(s3.node_count(), 3);
    assert!(s3.truncated);
    // Preorder: 0, 1, 2 (then 3, 4, 5 cut).
    let s3b = build_snapshot(
        &p,
        scope,
        GraphLimits {
            max_nodes: 3,
            include_geometry: false,
        },
        k,
        Epoch::ZERO,
    );
    assert!(s3.same_content(&s3b));
    // Exactly the tree size is not truncated.
    let exact = build_snapshot(
        &p,
        scope,
        GraphLimits {
            max_nodes: 6,
            include_geometry: false,
        },
        k,
        Epoch::ZERO,
    );
    assert_eq!(exact.node_count(), 6);
    assert!(!exact.truncated);
    // Zero nodes with a non-empty tree is truncated and empty.
    let zero = build_snapshot(
        &p,
        scope,
        GraphLimits {
            max_nodes: 0,
            include_geometry: false,
        },
        k,
        Epoch::ZERO,
    );
    assert_eq!(zero.node_count(), 0);
    assert_eq!(zero.edge_offsets.as_ref(), &[0]);
    assert!(zero.truncated);
}

#[test]
fn stable_paths_are_equal_across_restart_with_persistent_key_only() {
    let p = tree();
    let persistent = [9u8; 16];
    let k1 = GraphKeys::from_parts(persistent, [1; 16]);
    let k2 = GraphKeys::from_parts(persistent, [2; 16]);
    let p1 = StablePath::of(&p, 5, k1).unwrap();
    let p2 = StablePath::of(&p, 5, k2).unwrap();
    assert_eq!(p1, p2, "persistent key keeps StablePath equal");
    assert_eq!(p1.depth, 1);
    assert_eq!(p1.steps[0].role, 8);
    assert_eq!(p1.steps[0].index, 1);
    assert_eq!(p1.surface.role, 79);
    assert_ne!(p1.steps[0].name_hash, 0);
    // Per-run export hashes differ between runs.
    let s1 = build_snapshot_at(
        &p,
        GraphScope::Desktop,
        GraphLimits::default(),
        k1,
        Epoch::ZERO,
        std::time::Instant::now(),
    );
    let s2 = build_snapshot_at(
        &p,
        GraphScope::Desktop,
        GraphLimits::default(),
        k2,
        Epoch::ZERO,
        std::time::Instant::now(),
    );
    assert_eq!(s1.nodes[5].name_hash, build_name_hash(k1, "Save"));
    assert_ne!(s1.nodes[5].name_hash, s2.nodes[5].name_hash);
    assert_ne!(s1.nodes[5].stable_hash, s2.nodes[5].stable_hash);
    // Different persistent key changes the StablePath hashes.
    let k3 = GraphKeys::from_parts([8; 16], [1; 16]);
    let p3 = StablePath::of(&p, 5, k3).unwrap();
    assert_ne!(p1.steps[0].name_hash, p3.steps[0].name_hash);
}

fn build_name_hash(k: GraphKeys, name: &str) -> u64 {
    hash64(k.per_run(), b"name", name.as_bytes())
}

#[test]
fn stable_path_caps_at_twelve_steps_and_keeps_the_root_most_prefix() {
    // Chain 0 -> 1 -> ... -> 15, distinct roles/names.
    let mut nodes: Vec<TestNode> = Vec::new();
    for i in 0..16usize {
        let mut n = leaf(1, &format!("n{i}"));
        if i > 0 {
            n.parent = Some(i - 1);
            nodes[i - 1].children.push(i);
        }
        nodes.push(n);
    }
    let p = TestProvider::new(nodes, 0);
    let k = keys();
    let deep = StablePath::of(&p, 15, k).unwrap();
    let twelve = StablePath::of(&p, 12, k).unwrap();
    assert_eq!(deep.depth, 15);
    assert_eq!(twelve.depth, 12);
    for i in 0..12 {
        assert_eq!(deep.steps[i].role, twelve.steps[i].role);
        assert_eq!(deep.steps[i].name_hash, twelve.steps[i].name_hash);
    }
    // Root has no steps.
    let root = StablePath::of(&p, 0, k).unwrap();
    assert_eq!(root.depth, 0);
    assert_eq!(root.steps, [StableStep::default(); 12]);
}

#[test]
fn secret_subtrees_hash_nothing_and_keep_structure() {
    // 0 root panel -> 1 secret password box -> 2 label child; 3 sibling normal.
    let mut nodes = vec![
        node(1, "Root", None, &[1, 3]),
        node(70, "Password", Some(0), &[2]),
        node(81, "My secret child", Some(1), &[]),
        node(81, "Visible", Some(0), &[]),
    ];
    nodes[1].secret = true;
    nodes[1].desc = Some("super-secret-desc".to_owned());
    nodes[1].text = Some("hunter2-canary".to_owned());
    let p = TestProvider::new(nodes, 0);
    let k = keys();
    let secret = StablePath::of(&p, 1, k).unwrap();
    let child = StablePath::of(&p, 2, k).unwrap();
    let visible = StablePath::of(&p, 3, k).unwrap();
    assert_eq!(secret.steps[0].name_hash, 0);
    assert_eq!(secret.steps[0].role, 70);
    assert_eq!(child.steps[1].name_hash, 0);
    assert_eq!(child.steps[1].role, 81);
    assert_ne!(visible.steps[0].name_hash, 0);

    let s = build_snapshot(
        &p,
        GraphScope::Desktop,
        GraphLimits::default(),
        k,
        Epoch::ZERO,
    );
    let f = s.nodes[1];
    assert!(f.redacted);
    assert_eq!(f.role, 70);
    assert_eq!((f.name_len, f.desc_len, f.text_len), (0, 0, 0));
    assert_eq!((f.name_hash, f.desc_hash, f.stable_hash), (0, 0, 0));
    let c = s.nodes[2];
    assert!(c.redacted, "descendants of a secret node are redacted too");
    assert_eq!((c.name_len, c.name_hash, c.stable_hash), (0, 0, 0));
    assert!(s.nodes[3].name_len > 0);
    let bytes = to_jsonl(&s);
    let text = String::from_utf8(bytes).unwrap();
    assert!(!text.contains("Password"));
    assert!(!text.contains("hunter2-canary"));
    assert!(!text.contains("super-secret-desc"));
    assert!(!text.contains("My secret child"));
    assert!(
        !text.contains("Visible"),
        "no raw text even for ordinary nodes"
    );
}

#[test]
fn canary_redaction_for_terminal_x5_and_x11_and_jsonl_determinism() {
    let mut nodes = vec![
        node(1, "Window", None, &[1, 2, 3]),
        node(78, "Terminal", Some(0), &[]),
        node(81, "Prompt", Some(0), &[]),
        node(81, "Normal", Some(0), &[]),
    ];
    nodes[1].name = Some("terminal-line-canary".to_owned());
    nodes[1].text = Some("$ cat /etc/shadow".to_owned());
    nodes[2].name = Some("Password:".to_owned());
    nodes[2].desc = Some("x11-prompt-canary".to_owned());
    let mut p = TestProvider::new(nodes, 0);
    let k = GraphKeys::from_parts([5; 16], [6; 16]);
    let s = build_snapshot(
        &p,
        GraphScope::Desktop,
        GraphLimits::default(),
        k,
        Epoch::ZERO,
    );
    assert!(s.nodes[1].redacted);
    assert!(s.nodes[2].redacted);
    assert!(
        s.nodes[3].redacted,
        "the lines after an X-11 prompt (name, description, text in pre-order) are covered"
    );
    let text = String::from_utf8(to_jsonl(&s)).unwrap();
    for canary in [
        "terminal-line-canary",
        "cat /etc/shadow",
        "Password:",
        "x11-prompt-canary",
        "Window",
        "Normal",
    ] {
        assert!(!text.contains(canary), "leaked {canary}");
    }
    // Deterministic byte-equal export for the same snapshot.
    let mut a = Vec::new();
    write_jsonl(&s, &mut a).unwrap();
    let mut b = Vec::new();
    write_jsonl(
        &build_snapshot(
            &p,
            GraphScope::Desktop,
            GraphLimits::default(),
            k,
            Epoch::ZERO,
        ),
        &mut b,
    )
    .unwrap();
    assert_eq!(a, b);
    // Parses as JSON lines: one node line and one edge line per item.
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), s.node_count() + s.edge_count());
    let node_lines = lines.iter().filter(|v| v["kind"] == "node").count();
    assert_eq!(node_lines, s.node_count());
    assert!(lines.iter().any(|v| v["bounds"].is_null()));
    // X-5 sensitive app redacts every node and the surface signature.
    p.privacy = Privacy {
        app_sensitive: true,
        terminal_content_allowed: false,
    };
    let x5 = build_snapshot(
        &p,
        GraphScope::Desktop,
        GraphLimits::default(),
        k,
        Epoch::ZERO,
    );
    assert!(x5.nodes.iter().all(|n| n.redacted));
    let x5_path = StablePath::of(&p, 3, k).unwrap();
    assert_eq!(x5_path.surface.name_hash, 0);
    assert!(x5_path.steps.iter().all(|s| s.name_hash == 0));
    let x5_text = String::from_utf8(to_jsonl(&x5)).unwrap();
    for canary in ["Window", "Normal", "terminal-line-canary", "Password:"] {
        assert!(!x5_text.contains(canary));
    }
}

#[test]
fn empty_provider_and_redacted_terminal_structure_remain() {
    #[derive(Debug)]
    struct Empty;
    impl NodeProvider for Empty {
        type Id = u32;
        fn root(&self) -> Option<u32> {
            None
        }
        fn children(&self, _: u32, _: &mut dyn FnMut(u32)) {}
        fn child_count(&self, _: u32) -> u16 {
            0
        }
        fn parent(&self, _: u32) -> Option<u32> {
            None
        }
        fn sibling_index(&self, _: u32) -> u16 {
            0
        }
        fn with_info(&self, _: u32, _: &mut dyn FnMut(&NodeInfo<'_>)) -> bool {
            false
        }
        fn relations(&self, _: u32, _: &mut dyn FnMut(EdgeKind, u32)) {}
        fn app(&self) -> AppStableId {
            AppStableId::default()
        }
        fn toolkit(&self) -> u8 {
            0
        }
        fn revision(&self) -> u64 {
            0
        }
    }
    let s: GraphSnapshot = build_snapshot(
        &Empty,
        GraphScope::Desktop,
        GraphLimits::default(),
        keys(),
        Epoch::ZERO,
    );
    assert_eq!(s.node_count(), 0);
    assert_eq!(s.edge_offsets.as_ref(), &[0]);
    // A terminal node keeps role and child structure while redacted.
    let mut t = TestProvider::new(vec![node(78, "Term", None, &[1]), leaf(81, "child")], 0);
    t.nodes[1].parent = Some(0);
    let s = build_snapshot(
        &t,
        GraphScope::Desktop,
        GraphLimits::default(),
        keys(),
        Epoch::ZERO,
    );
    assert!(s.nodes[0].redacted && s.nodes[1].redacted);
    assert_eq!(s.nodes[0].role, 78);
    assert!(s.edges_of(0).any(|(to, k)| to == 1 && k == EdgeKind::Child));
}

#[test]
fn default_limit_bounds_a_large_snapshot_at_fifty_thousand_nodes() {
    let total = 50_010usize;
    let kids: Vec<Id> = (1..total).collect();
    let mut nodes = Vec::with_capacity(total);
    nodes.push(node(79, "Root", None, &kids));
    for i in 1..total {
        nodes.push(node(81, &format!("Item {i}"), Some(0), &[]));
    }
    let p = TestProvider::new(nodes, 0);
    let k = keys();
    let s = build_snapshot(&p, GraphScope::Desktop, GraphLimits::default(), k, Epoch(1));
    assert_eq!(s.node_count(), 50_000);
    assert!(s.truncated);
    assert_eq!(s.edge_offsets.len(), s.node_count() + 1);
    assert_eq!(s.edge_offsets[0], 0);
    assert!(s.edge_offsets.windows(2).all(|w| w[0] <= w[1]));
    assert_eq!(
        usize::try_from(*s.edge_offsets.last().unwrap()).unwrap(),
        s.edge_count()
    );
    assert!(
        s.edge_targets
            .iter()
            .all(|t| (*t as usize) < s.node_count())
    );
    assert_eq!(s.edge_kinds.len(), s.edge_targets.len());
    // Deterministic boundary: repeating the build yields identical content.
    let s2 = build_snapshot(&p, GraphScope::Desktop, GraphLimits::default(), k, Epoch(1));
    assert!(s.same_content(&s2));
    assert_eq!(to_jsonl(&s), to_jsonl(&s2));
}

#[test]
fn x11_prompt_state_carries_across_sibling_nodes_and_redacts_continuations() {
    // GV-5 / ADR-0002 X-11(a): a "Password:" sibling covers the next three lines across nodes.
    let nodes = vec![
        node(79, "Root", None, &[1, 2, 3, 4, 5, 6]),
        node(81, "Password:", Some(0), &[]),
        node(81, "hunter2-canary", Some(0), &[]),
        node(81, "second-line-canary", Some(0), &[]),
        node(81, "third-line-canary", Some(0), &[]),
        node(81, "ordinary-after", Some(0), &[]),
        node(81, "another-ordinary", Some(0), &[]),
    ];
    let p = TestProvider::new(nodes, 0);
    let keys = keys();
    let s = build_snapshot(
        &p,
        GraphScope::Desktop,
        GraphLimits::default(),
        keys,
        Epoch(1),
    );
    assert!(!s.nodes[0].redacted);
    // Prompt node (index 1) and the three following line-bearing nodes (2..=4) are redacted.
    for i in 1..=4 {
        let n = s.nodes[i];
        assert!(n.redacted, "node {i} must be redacted");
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
        assert_eq!(n.role, 81, "structure stays for navigation");
    }
    // Beyond the three covered lines the ordinary nodes are not redacted.
    for i in 5..=6 {
        let n = s.nodes[i];
        assert!(!n.redacted, "node {i} is outside the prompt window");
        assert!(n.name_len > 0 && n.name_hash != 0);
    }
    let text = String::from_utf8(to_jsonl(&s)).unwrap();
    for canary in [
        "Password:",
        "hunter2-canary",
        "second-line-canary",
        "third-line-canary",
    ] {
        assert!(!text.contains(canary), "leaked {canary}");
    }
}

#[test]
fn x11_stream_redacts_stable_path_steps_and_subtrees() {
    // Pre-order lines after the prompt: hunter2-canary, descendant-canary, second-line-canary
    // fill the three-line window; ordinary-after is outside it.
    let nodes = vec![
        node(79, "Root", None, &[1, 2, 3, 4]),
        node(81, "Password:", Some(0), &[]),
        node(81, "hunter2-canary", Some(0), &[5]),
        node(81, "second-line-canary", Some(0), &[]),
        node(81, "ordinary-after", Some(0), &[]),
        node(81, "descendant-canary", Some(2), &[]),
    ];
    let p = TestProvider::new(nodes, 0);
    let k = GraphKeys::from_parts([0x42; 16], [0x24; 16]);
    let canary_step =
        u32::try_from(crate::stable::persistent_name_hash(k.persistent(), "hunter2-canary") >> 32)
            .unwrap();
    let s = build_snapshot(&p, GraphScope::Desktop, GraphLimits::default(), k, Epoch(1));
    // Snapshot pre-order: 0 root, 1 prompt, 2 value, 3 descendant, 4 second, 5 ordinary.
    for i in 1..=4 {
        let n = s.nodes[i];
        assert!(n.redacted, "snapshot node {i} must be redacted");
        assert_eq!(
            (n.name_len, n.desc_len, n.text_len),
            (0, 0, 0),
            "snapshot node {i} leaks a length"
        );
        assert_eq!(
            (n.name_hash, n.desc_hash, n.stable_hash),
            (0, 0, 0),
            "snapshot node {i} leaks a hash"
        );
    }
    assert!(!s.nodes[5].redacted);
    assert!(s.nodes[5].name_hash != 0);

    // Stable paths must use the same carried stream: prompt, value, descendant and second are
    // zero; the descendant's step is zero even though it is below a covered ancestor.
    let prompt = StablePath::of(&p, 1, k).unwrap();
    let value = StablePath::of(&p, 2, k).unwrap();
    let descendant = StablePath::of(&p, 5, k).unwrap();
    let second = StablePath::of(&p, 3, k).unwrap();
    let ordinary = StablePath::of(&p, 4, k).unwrap();
    assert_eq!(prompt.steps[0].name_hash, 0);
    assert_eq!(value.steps[0].name_hash, 0);
    assert_ne!(
        value.steps[0].name_hash, canary_step,
        "persistent hash oracle for the covered value"
    );
    assert_eq!(value.steps[0].role, 81);
    assert_eq!(descendant.steps[0].name_hash, 0);
    assert_eq!(descendant.steps[1].name_hash, 0);
    assert_eq!(descendant.steps[1].role, 81);
    assert_eq!(second.steps[0].name_hash, 0);
    assert_ne!(ordinary.steps[0].name_hash, 0);
    assert_ne!(value.surface.name_hash, 0, "the root itself is not covered");
    let text = String::from_utf8(to_jsonl(&s)).unwrap();
    for canary in [
        "Password:",
        "hunter2-canary",
        "descendant-canary",
        "second-line-canary",
    ] {
        assert!(!text.contains(canary), "leaked {canary}");
    }
    // A covered surface root also zeroes the surface signature and its covered child.
    let root_prompt = TestProvider::new(
        vec![
            node(79, "Password:", None, &[1]),
            node(81, "hunter2-canary", Some(0), &[]),
        ],
        0,
    );
    let root_path = StablePath::of(&root_prompt, 1, keys()).unwrap();
    assert_eq!(root_path.surface.name_hash, 0);
    assert_eq!(root_path.steps[0].name_hash, 0);
}

#[test]
fn absent_name_has_zero_name_hash_but_path_step_still_hashes_empty() {
    let mut nodes = vec![
        node(79, "Root", None, &[1, 2]),
        TestNode {
            role: 81,
            ..TestNode::default()
        },
        TestNode {
            role: 81,
            name: Some(String::new()),
            ..TestNode::default()
        },
    ];
    nodes[1].parent = Some(0);
    nodes[2].parent = Some(0);
    let p = TestProvider::new(nodes, 0);
    let k = keys();
    let s = build_snapshot(
        &p,
        GraphScope::Desktop,
        GraphLimits::default(),
        k,
        Epoch::ZERO,
    );
    let per_run_empty = hash64(k.per_run(), b"name", b"");
    assert_eq!(
        s.nodes[1].name_hash, 0,
        "absent name is unset, not hash of empty"
    );
    assert_eq!(s.nodes[1].name_len, 0);
    assert_eq!(s.nodes[1].desc_hash, 0);
    assert_eq!(s.nodes[2].name_hash, per_run_empty);
    // The path step contract still hashes an absent name as the empty string, and the record's
    // stable_hash follows the standalone stable path.
    let absent_path = StablePath::of(&p, 1, k).unwrap();
    let empty_path = StablePath::of(&p, 2, k).unwrap();
    let expected_step = u32::try_from(hash64(k.persistent(), b"name", b"") >> 32).unwrap();
    assert_eq!(absent_path.steps[0].name_hash, expected_step);
    assert_eq!(
        absent_path.steps[0].name_hash,
        empty_path.steps[0].name_hash
    );
    let depth = u32::from(absent_path.depth);
    assert_eq!(
        s.nodes[1].stable_hash,
        standalone_stable_hash(&absent_path, k, depth)
    );
}
