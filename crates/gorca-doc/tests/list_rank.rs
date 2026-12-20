// SPDX-License-Identifier: GPL-3.0-or-later
//! ADR-0030 section 2.7: signed-weight set rank on the document treap.
//!
//! * the 148-op vector suite of `tools/research/list_position/vectors.json` (M-2b);
//! * seeded random op sequences against an oracle recomputed from the tree after every step
//!   (proptest is not vendored, so failures print the seed and step), with `validate()` (the W
//!   invariant, the summaries and the detached-subtree sums) after every step;
//! * hand-written cases for the edge rules (nearest-list ownership, hidden lists, the root
//!   sentinel, detached subtrees that carry items).

#![allow(
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::ignored_unit_patterns,
    clippy::type_complexity,
    clippy::unwrap_used,
    clippy::expect_used
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use gorca_doc::web::synth::Rng;
use gorca_doc::web::{
    Cat, ChildSpec, DocNodeId, DocOp, NodeFlags, NodeSpec, PropsPatch, SubtreeSpec, WebDoc,
};
use gorca_model::sem::SemRole;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum K {
    Item,
    List,
    Other,
}

fn spec_of(k: K, hidden: bool, children: Vec<SubtreeSpec>) -> SubtreeSpec {
    let role = match k {
        K::Item => SemRole::ListItem,
        K::List => SemRole::List,
        K::Other => SemRole::Generic,
    };
    let mut n = NodeSpec::new(role);
    if hidden {
        n = n.flags(NodeFlags::HIDDEN);
    }
    SubtreeSpec::with_children(n, children)
}

fn role_of(k: K) -> SemRole {
    match k {
        K::Item => SemRole::ListItem,
        K::List => SemRole::List,
        K::Other => SemRole::Generic,
    }
}

fn kind_of(doc: &WebDoc, id: DocNodeId) -> K {
    let c = doc.node(id).expect("live node").cats;
    if c.intersects(Cat::LIST) {
        K::List
    } else if c.intersects(Cat::LIST_ITEM) {
        K::Item
    } else {
        K::Other
    }
}

/// Members of every list (document order), recomputed from the tree links alone. The root is a
/// sentinel and is left out.
fn oracle(doc: &WebDoc) -> BTreeMap<DocNodeId, Vec<DocNodeId>> {
    let mut out: BTreeMap<DocNodeId, Vec<DocNodeId>> = BTreeMap::new();
    let Some(root) = doc.root() else { return out };
    let mut stack: Vec<(DocNodeId, Option<DocNodeId>)> = vec![(root, None)];
    while let Some((x, owner)) = stack.pop() {
        let k = if x == root { K::Other } else { kind_of(doc, x) };
        if k == K::Item
            && let Some(o) = owner
        {
            out.entry(o).or_default().push(x);
        }
        let next = if k == K::List {
            out.entry(x).or_default();
            Some(x)
        } else {
            owner
        };
        let kids: Vec<DocNodeId> = doc.children(x).collect();
        for c in kids.into_iter().rev() {
            stack.push((c, next));
        }
    }
    out
}

fn check_against_oracle(doc: &WebDoc, ctx: &str) {
    if let Err(e) = doc.validate() {
        panic!("{ctx}: validate: {e}");
    }
    let o = oracle(doc);
    for (list, items) in &o {
        assert_eq!(
            doc.list_count(*list),
            Some(items.len() as u32),
            "{ctx}: count"
        );
        for (k, it) in items.iter().enumerate() {
            assert_eq!(
                doc.list_rank(*it),
                Some((*list, k as u32 + 1)),
                "{ctx}: rank of item {k}"
            );
            assert_eq!(doc.list_owner(*it), Some(*list), "{ctx}: owner");
            assert_eq!(doc.list_kth(*list, k as u32), Some(*it), "{ctx}: kth {k}");
        }
        assert_eq!(
            doc.list_kth(*list, items.len() as u32),
            None,
            "{ctx}: kth past the end"
        );
    }
    // Items with no list above them, lists the oracle never saw (none), other nodes: no answer.
    for id in doc.preorder() {
        let listed = o.values().any(|v| v.contains(&id));
        if !listed {
            assert_eq!(doc.list_rank(id), None, "{ctx}: unowned item has a rank");
        }
        if !o.contains_key(&id) {
            assert_eq!(doc.list_count(id), None, "{ctx}: non-list has a count");
        }
    }
}

// ------------------------------------------------------------------------ the vector suite

fn parse_spec(v: &serde_json::Value) -> SubtreeSpec {
    let a = v.as_array().expect("spec array");
    let k = match a[0].as_str().expect("role") {
        "item" => K::Item,
        "list" => K::List,
        _ => K::Other,
    };
    let hidden = a[1].as_bool().expect("hidden");
    let kids = a[2]
        .as_array()
        .expect("children")
        .iter()
        .map(parse_spec)
        .collect();
    spec_of(k, hidden, kids)
}

fn kind_from(s: &str) -> K {
    match s {
        "item" => K::Item,
        "list" => K::List,
        _ => K::Other,
    }
}

struct Harness {
    doc: WebDoc,
    ids: Vec<DocNodeId>,
}

impl Harness {
    fn new(seed: u64) -> Self {
        let mut doc = WebDoc::new(seed);
        let out = doc
            .apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(spec_of(K::Other, false, Vec::new())),
            })
            .expect("root");
        Harness {
            doc,
            ids: out.created,
        }
    }

    fn insert(&mut self, parent: usize, index: usize, spec: SubtreeSpec) {
        let p = self.ids[parent];
        let before = self.doc.children(p).nth(index);
        let out = self
            .doc
            .apply(&DocOp::InsertSubtree {
                parent: Some(p),
                before,
                subtree: Arc::new(spec),
            })
            .expect("insert");
        self.ids.extend(out.created);
    }

    fn remove(&mut self, node: usize) {
        let id = self.ids[node];
        self.doc
            .apply(&DocOp::RemoveSubtree { id })
            .expect("remove");
        self.doc.apply(&DocOp::Reap { id: Some(id) }).expect("reap");
    }

    fn mv(&mut self, node: usize, parent: usize, index: usize) {
        let id = self.ids[node];
        let p = self.ids[parent];
        let before = self.doc.children(p).filter(|c| *c != id).nth(index);
        self.doc
            .apply(&DocOp::MoveSubtree {
                id,
                parent: p,
                before,
            })
            .expect("move");
    }

    fn props(&mut self, node: usize, role: Option<K>, hidden: Option<bool>) {
        let id = self.ids[node];
        let cur = self.doc.node(id).expect("live").flags;
        let flags = hidden.map(|h| {
            if h {
                NodeFlags(cur.0 | NodeFlags::HIDDEN.0)
            } else {
                NodeFlags(cur.0 & !NodeFlags::HIDDEN.0)
            }
        });
        self.doc
            .apply(&DocOp::SetProps {
                id,
                patch: PropsPatch {
                    role: role.map(role_of),
                    flags,
                    ..PropsPatch::default()
                },
            })
            .expect("props");
    }

    /// A synthetic container over `children[i..j]` of `parent` (ADR-0029 wrap): a new node, the
    /// run hoisted into it, then the role.
    fn wrap(&mut self, parent: usize, i: usize, j: usize, role: K) {
        let p = self.ids[parent];
        let members: Vec<DocNodeId> = self.doc.children(p).skip(i).take(j - i).collect();
        let before = Some(members[0]);
        let out = self
            .doc
            .apply(&DocOp::InsertSubtree {
                parent: Some(p),
                before,
                subtree: Arc::new(spec_of(K::Other, false, Vec::new())),
            })
            .expect("wrap insert");
        let n = out.created[0];
        self.ids.push(n);
        self.doc
            .apply(&DocOp::SyncChildren {
                parent: n,
                desired: members.iter().map(|m| ChildSpec::Existing(*m)).collect(),
            })
            .expect("wrap sync");
        self.doc
            .apply(&DocOp::SetProps {
                id: n,
                patch: PropsPatch {
                    role: Some(role_of(role)),
                    ..PropsPatch::default()
                },
            })
            .expect("wrap role");
    }

    fn dissolve(&mut self, node: usize) {
        let n = self.ids[node];
        self.doc
            .apply(&DocOp::SetProps {
                id: n,
                patch: PropsPatch {
                    role: Some(SemRole::Generic),
                    ..PropsPatch::default()
                },
            })
            .expect("dissolve role");
        let parent = self.doc.parent(n).expect("parent");
        let mut desired = Vec::new();
        for c in self.doc.children(parent) {
            if c == n {
                desired.extend(self.doc.children(n).map(ChildSpec::Existing));
            } else {
                desired.push(ChildSpec::Existing(c));
            }
        }
        self.doc
            .apply(&DocOp::SyncChildren { parent, desired })
            .expect("dissolve sync");
        self.doc
            .apply(&DocOp::Reap { id: Some(n) })
            .expect("dissolve reap");
    }
}

#[test]
fn the_148_op_vector_suite_agrees_after_every_op() {
    let raw = include_str!("../../../tools/research/list_position/vectors.json");
    let scenarios: serde_json::Value = serde_json::from_str(raw).expect("vectors.json");
    let mut total_ops = 0;
    for sc in scenarios.as_array().expect("scenarios") {
        let name = sc["name"].as_str().expect("name");
        let ops = sc["ops"].as_array().expect("ops");
        let expect = sc["expect"].as_array().expect("expect");
        assert_eq!(ops.len(), expect.len(), "{name}");
        let mut h = Harness::new(7);
        for (n, (op, want)) in ops.iter().zip(expect).enumerate() {
            let u = |k: &str| op[k].as_u64().expect(k) as usize;
            match op["op"].as_str().expect("op") {
                "insert" => {
                    let first = h.ids.len();
                    h.insert(u("parent"), u("index"), parse_spec(&op["spec"]));
                    assert_eq!(first, u("id"), "{name} op {n}: id allocation");
                }
                "remove" => h.remove(u("node")),
                "move" => h.mv(u("node"), u("parent"), u("index")),
                "props" => h.props(
                    u("node"),
                    op.get("role").and_then(|r| r.as_str()).map(kind_from),
                    op.get("hidden").and_then(serde_json::Value::as_bool),
                ),
                "wrap" => {
                    h.wrap(
                        u("parent"),
                        u("from"),
                        u("to"),
                        kind_from(op["role"].as_str().expect("role")),
                    );
                    assert_eq!(h.ids.len() - 1, u("id"), "{name} op {n}: wrap id");
                }
                "dissolve" => h.dissolve(u("node")),
                other => panic!("{name} op {n}: unknown op {other}"),
            }
            let ctx = format!("{name} op {n}");
            h.doc.validate().unwrap_or_else(|e| panic!("{ctx}: {e}"));
            let want: BTreeMap<usize, Vec<usize>> = want
                .as_object()
                .expect("expect map")
                .iter()
                .map(|(k, v)| {
                    (
                        k.parse().expect("list id"),
                        v.as_array()
                            .expect("members")
                            .iter()
                            .map(|m| m.as_u64().expect("member") as usize)
                            .collect(),
                    )
                })
                .collect();
            let live: Vec<usize> = (0..h.ids.len())
                .filter(|i| h.doc.is_attached(h.ids[*i]))
                .collect();
            // Every list of the document: expected members (an absent entry means none).
            for &i in &live {
                if i == 0 || kind_of(&h.doc, h.ids[i]) != K::List {
                    assert!(
                        !want.contains_key(&i),
                        "{ctx}: {i} is not a list but has members"
                    );
                    continue;
                }
                let members = want.get(&i).cloned().unwrap_or_default();
                let list = h.ids[i];
                assert_eq!(
                    h.doc.list_count(list),
                    Some(members.len() as u32),
                    "{ctx}: count {i}"
                );
                for (k, m) in members.iter().enumerate() {
                    assert_eq!(
                        h.doc.list_rank(h.ids[*m]),
                        Some((list, k as u32 + 1)),
                        "{ctx}: rank of {m} in {i}"
                    );
                    assert_eq!(
                        h.doc.list_kth(list, k as u32),
                        Some(h.ids[*m]),
                        "{ctx}: kth {k} of {i}"
                    );
                }
                assert_eq!(h.doc.list_kth(list, members.len() as u32), None, "{ctx}");
            }
            total_ops += 1;
        }
    }
    assert_eq!(total_ops, 148, "the suite has 148 ops");
}

// ------------------------------------------------------------------------ random sequences

fn rand_spec(rng: &mut Rng, depth: u32) -> SubtreeSpec {
    let k = match rng.below(8) {
        0..=3 => K::Item,
        4 => K::List,
        _ => K::Other,
    };
    let hidden = rng.below(100) < 8;
    let mut kids = Vec::new();
    if depth > 0 {
        for _ in 0..[0, 0, 1, 2, 3, 4][rng.below(6)] {
            kids.push(rand_spec(rng, depth - 1));
        }
    }
    spec_of(k, hidden, kids)
}

fn is_ancestor_or_self(doc: &WebDoc, a: DocNodeId, mut b: DocNodeId) -> bool {
    loop {
        if a == b {
            return true;
        }
        match doc.parent(b) {
            Some(p) => b = p,
            None => return false,
        }
    }
}

/// One random mutation. Returns the op's name for the tally.
fn random_step(doc: &mut WebDoc, rng: &mut Rng, synth: &mut Vec<DocNodeId>) -> &'static str {
    let nodes: Vec<DocNodeId> = doc.preorder().collect();
    let pick = rng.below(24);
    if pick < 6 || nodes.len() < 4 {
        let p = nodes[rng.below(nodes.len())];
        let kids: Vec<DocNodeId> = doc.children(p).collect();
        let at = rng.below(kids.len() + 1);
        doc.apply(&DocOp::InsertSubtree {
            parent: Some(p),
            before: kids.get(at).copied(),
            subtree: Arc::new(rand_spec(rng, 3)),
        })
        .expect("insert");
        return "insert";
    }
    let x = nodes[1 + rng.below(nodes.len() - 1)];
    match pick {
        6..=7 => {
            if synth.iter().any(|s| is_ancestor_or_self(doc, x, *s)) {
                return "skip";
            }
            doc.apply(&DocOp::RemoveSubtree { id: x }).expect("remove");
            if rng.below(3) == 0 {
                // Re-attach the defunct subtree somewhere else (identity-preserving re-match).
                let live: Vec<DocNodeId> = doc.preorder().collect();
                let p = live[rng.below(live.len())];
                let kids: Vec<DocNodeId> = doc.children(p).collect();
                doc.apply(&DocOp::AttachSubtree {
                    id: x,
                    parent: p,
                    before: kids.get(rng.below(kids.len() + 1)).copied(),
                })
                .expect("attach");
                "reattach"
            } else {
                if rng.below(2) == 0 {
                    doc.apply(&DocOp::Reap { id: Some(x) }).expect("reap");
                }
                "remove"
            }
        }
        8..=9 => {
            let p = nodes[rng.below(nodes.len())];
            if is_ancestor_or_self(doc, x, p) || synth.contains(&x) {
                return "skip";
            }
            let kids: Vec<DocNodeId> = doc.children(p).filter(|c| *c != x).collect();
            doc.apply(&DocOp::MoveSubtree {
                id: x,
                parent: p,
                before: kids.get(rng.below(kids.len() + 1)).copied(),
            })
            .expect("move");
            "move"
        }
        10..=14 => {
            let k = [K::Item, K::List, K::Other][rng.below(3)];
            doc.apply(&DocOp::SetProps {
                id: x,
                patch: PropsPatch {
                    role: Some(role_of(k)),
                    ..PropsPatch::default()
                },
            })
            .expect("role");
            "role"
        }
        15..=16 => {
            let cur = doc.node(x).expect("live").flags;
            let flags = if cur.contains(NodeFlags::HIDDEN) {
                NodeFlags(cur.0 & !NodeFlags::HIDDEN.0)
            } else {
                NodeFlags(cur.0 | NodeFlags::HIDDEN.0)
            };
            doc.apply(&DocOp::SetProps {
                id: x,
                patch: PropsPatch {
                    flags: Some(flags),
                    ..PropsPatch::default()
                },
            })
            .expect("hide");
            "hide"
        }
        17..=19 => {
            let p = nodes[rng.below(nodes.len())];
            let kids: Vec<DocNodeId> = doc.children(p).collect();
            if kids.len() < 2 {
                return "skip";
            }
            let i = rng.below(kids.len() - 1);
            let j = i + 2 + rng.below(kids.len() - i - 1);
            let members = kids[i..j].to_vec();
            let out = doc
                .apply(&DocOp::InsertSubtree {
                    parent: Some(p),
                    before: Some(members[0]),
                    subtree: Arc::new(spec_of(K::Other, false, Vec::new())),
                })
                .expect("wrap insert");
            let n = out.created[0];
            doc.apply(&DocOp::SyncChildren {
                parent: n,
                desired: members.iter().map(|m| ChildSpec::Existing(*m)).collect(),
            })
            .expect("wrap sync");
            let role = [SemRole::List, SemRole::Generic][rng.below(2)];
            doc.apply(&DocOp::SetProps {
                id: n,
                patch: PropsPatch {
                    role: Some(role),
                    ..PropsPatch::default()
                },
            })
            .expect("wrap role");
            synth.push(n);
            "wrap"
        }
        20..=21 => {
            if synth.is_empty() {
                return "skip";
            }
            let n = synth.swap_remove(rng.below(synth.len()));
            doc.apply(&DocOp::SetProps {
                id: n,
                patch: PropsPatch {
                    role: Some(SemRole::Generic),
                    ..PropsPatch::default()
                },
            })
            .expect("dissolve role");
            let parent = doc.parent(n).expect("parent");
            let mut desired = Vec::new();
            for c in doc.children(parent) {
                if c == n {
                    desired.extend(doc.children(n).map(ChildSpec::Existing));
                } else {
                    desired.push(ChildSpec::Existing(c));
                }
            }
            doc.apply(&DocOp::SyncChildren { parent, desired })
                .expect("dissolve sync");
            doc.apply(&DocOp::Reap { id: Some(n) })
                .expect("dissolve reap");
            "dissolve"
        }
        _ => {
            // Reorder the children of a random node.
            let p = nodes[rng.below(nodes.len())];
            let mut kids: Vec<DocNodeId> = doc.children(p).collect();
            if kids.len() < 2 {
                return "skip";
            }
            let a = rng.below(kids.len());
            let b = rng.below(kids.len());
            kids.swap(a, b);
            doc.apply(&DocOp::ReorderChildren {
                parent: p,
                order: kids,
            })
            .expect("reorder");
            "reorder"
        }
    }
}

#[test]
fn random_ops_agree_with_the_oracle_after_every_step() {
    let mut tally: BTreeMap<&str, usize> = BTreeMap::new();
    for seed in 0..120u64 {
        let mut rng = Rng::new(seed + 1);
        let mut h = Harness::new(seed);
        let mut synth: Vec<DocNodeId> = Vec::new();
        for step in 0..70 {
            let op = random_step(&mut h.doc, &mut rng, &mut synth);
            *tally.entry(op).or_default() += 1;
            // A node a reap or a remove took away is no longer a synthetic container.
            synth.retain(|s| h.doc.is_attached(*s));
            check_against_oracle(&h.doc, &format!("seed {seed} step {step} ({op})"));
        }
    }
    for op in [
        "insert", "remove", "reattach", "move", "role", "hide", "wrap", "dissolve", "reorder",
    ] {
        assert!(
            tally.get(op).copied().unwrap_or(0) > 20,
            "op {op} barely ran: {tally:?}"
        );
    }
}

// ------------------------------------------------------------------------ hand-written cases

fn item(children: Vec<SubtreeSpec>) -> SubtreeSpec {
    spec_of(K::Item, false, children)
}
fn list(children: Vec<SubtreeSpec>) -> SubtreeSpec {
    spec_of(K::List, false, children)
}
fn other(children: Vec<SubtreeSpec>) -> SubtreeSpec {
    spec_of(K::Other, false, children)
}

#[test]
fn items_behind_wrappers_belong_to_the_nearest_list_and_nested_lists_are_separate() {
    let mut h = Harness::new(1);
    // list [ item, div [ item, item ], item [ list [ item, item ] ], item ]
    h.insert(
        0,
        0,
        list(vec![
            item(vec![]),
            other(vec![item(vec![]), item(vec![])]),
            item(vec![list(vec![item(vec![]), item(vec![])])]),
            item(vec![]),
        ]),
    );
    let d = &h.doc;
    let outer = h.ids[1];
    assert_eq!(d.list_count(outer), Some(5));
    let nested = h.ids[7];
    assert_eq!(d.list_count(nested), Some(2));
    // Items 2 (first), 4 and 5 (behind the div), 6 (holds the nested list), 10 (last).
    let want_outer = [h.ids[2], h.ids[4], h.ids[5], h.ids[6], h.ids[10]];
    for (k, it) in want_outer.iter().enumerate() {
        assert_eq!(
            d.list_rank(*it),
            Some((outer, k as u32 + 1)),
            "outer item {k}"
        );
    }
    assert_eq!(d.list_rank(h.ids[8]), Some((nested, 1)));
    assert_eq!(d.list_rank(h.ids[9]), Some((nested, 2)));
    check_against_oracle(d, "nested");
}

#[test]
fn the_document_root_is_never_reported_and_an_unowned_item_has_no_rank() {
    let mut h = Harness::new(2);
    h.insert(0, 0, item(vec![]));
    h.insert(0, 1, list(vec![item(vec![])]));
    assert_eq!(h.doc.list_count(h.ids[0]), None);
    assert_eq!(
        h.doc.list_rank(h.ids[1]),
        None,
        "an item outside every list"
    );
    assert_eq!(h.doc.list_rank(h.ids[3]), Some((h.ids[2], 1)));
    assert_eq!(h.doc.list_kth(h.ids[0], 0), None);
    h.doc.validate().unwrap();
}

#[test]
fn a_hidden_list_stops_owning_and_its_items_fall_to_the_outer_list() {
    let mut h = Harness::new(3);
    h.insert(
        0,
        0,
        list(vec![item(vec![]), list(vec![item(vec![]), item(vec![])])]),
    );
    assert_eq!(h.doc.list_count(h.ids[1]), Some(1));
    h.props(3, None, Some(true));
    assert_eq!(
        h.doc.list_count(h.ids[1]),
        Some(3),
        "items now belong to the outer list"
    );
    assert_eq!(
        h.doc.list_count(h.ids[3]),
        None,
        "a hidden list is not a list"
    );
    assert_eq!(h.doc.list_rank(h.ids[5]), Some((h.ids[1], 3)));
    h.props(3, None, Some(false));
    assert_eq!(h.doc.list_count(h.ids[3]), Some(2));
    assert_eq!(h.doc.list_count(h.ids[1]), Some(1));
    h.doc.validate().unwrap();
}

#[test]
fn a_role_patch_on_a_node_with_many_item_children_is_one_weight_change() {
    let mut h = Harness::new(4);
    let kids: Vec<SubtreeSpec> = (0..2000).map(|_| item(vec![])).collect();
    h.insert(0, 0, other(kids));
    assert_eq!(h.doc.list_count(h.ids[1]), None);
    h.props(1, Some(K::List), None);
    assert_eq!(h.doc.list_count(h.ids[1]), Some(2000));
    assert_eq!(h.doc.list_rank(h.ids[1000]), Some((h.ids[1], 999)));
    assert_eq!(h.doc.list_kth(h.ids[1], 1999), Some(h.ids[2001]));
    h.props(1, Some(K::Other), None);
    assert_eq!(h.doc.list_count(h.ids[1]), None);
    assert_eq!(h.doc.list_rank(h.ids[1000]), None);
    h.doc.validate().unwrap();
}

#[test]
fn a_defunct_subtree_keeps_its_items_and_hands_them_back_on_reattach() {
    let mut h = Harness::new(5);
    h.insert(0, 0, list(vec![item(vec![]), item(vec![]), item(vec![])]));
    h.insert(0, 1, list(vec![item(vec![])]));
    let first = h.ids[1];
    let second = h.ids[5];
    let moved = h.ids[3];
    assert_eq!(h.doc.list_count(first), Some(3));
    h.doc.apply(&DocOp::RemoveSubtree { id: moved }).unwrap();
    assert_eq!(
        h.doc.list_count(first),
        Some(2),
        "the owner lost the detached item"
    );
    h.doc.validate().unwrap();
    h.doc
        .apply(&DocOp::AttachSubtree {
            id: moved,
            parent: second,
            before: None,
        })
        .unwrap();
    assert_eq!(h.doc.list_count(second), Some(2));
    assert_eq!(h.doc.list_rank(moved), Some((second, 2)));
    assert_eq!(h.doc.list_rank(h.ids[4]), Some((first, 2)));
    h.doc.validate().unwrap();
}
