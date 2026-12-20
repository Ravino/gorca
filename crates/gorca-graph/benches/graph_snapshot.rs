// SPDX-License-Identifier: GPL-3.0-or-later
//! G1: `graph_snapshot` build cost at 10k and 100k nodes (ADR-0035 §2.10, plan S-16).
//!
//! Builds a balanced synthetic tree, then times `build_snapshot` (CSR + feature records +
//! geometry over the first 512 bounds-bearing nodes) and reports best/median/p99 in ms.
//!
//! Run: `cargo bench -p gorca-graph --bench graph_snapshot`
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::print_stdout,
    clippy::unwrap_used
)]

use std::sync::Arc;
use std::time::Instant;

use gorca_graph::{
    AppStableId, EdgeKind, GraphKeys, GraphLimits, GraphMeta, GraphScope, GraphSnapshot, NodeInfo,
    NodeProvider, Privacy, build_snapshot,
};
use gorca_model::Epoch;

const BRANCH: usize = 8;
const GEOMETRY_NODES: usize = 512;

struct Tree {
    n: usize,
    names: Vec<String>,
    descs: Vec<String>,
    texts: Vec<String>,
    roles: Vec<u16>,
}

impl Tree {
    fn new(n: usize) -> Self {
        let mut names = Vec::with_capacity(n);
        let mut descs = Vec::with_capacity(n);
        let mut texts = Vec::with_capacity(n);
        let mut roles = Vec::with_capacity(n);
        for i in 0..n {
            names.push(format!("node-{i}-{}", i % 97));
            descs.push(if i % 5 == 0 {
                format!("description for node {i}")
            } else {
                String::new()
            });
            texts.push(format!("text body of node {i} with words"));
            roles.push(match i % 7 {
                0 => 4,
                1 => 8,
                2 => 28,
                3 => 31,
                4 => 49,
                5 => 70,
                _ => 1,
            });
        }
        Self {
            n,
            names,
            descs,
            texts,
            roles,
        }
    }
}

impl NodeProvider for Tree {
    type Id = usize;

    fn root(&self) -> Option<usize> {
        (self.n > 0).then_some(0)
    }

    fn children(&self, id: usize, f: &mut dyn FnMut(usize)) {
        let first = id.saturating_mul(BRANCH).saturating_add(1);
        let end = first.saturating_add(BRANCH).min(self.n);
        for c in first..end {
            f(c);
        }
    }

    fn child_count(&self, id: usize) -> u16 {
        let first = id.saturating_mul(BRANCH).saturating_add(1);
        let end = first.saturating_add(BRANCH).min(self.n);
        u16::try_from(end.saturating_sub(first)).unwrap_or(u16::MAX)
    }

    fn parent(&self, id: usize) -> Option<usize> {
        (id != 0).then(|| (id - 1) / BRANCH)
    }

    fn sibling_index(&self, id: usize) -> u16 {
        if id == 0 {
            return 0;
        }
        u16::try_from((id - 1) % BRANCH).unwrap_or(0)
    }

    fn with_info(&self, id: usize, f: &mut dyn FnMut(&NodeInfo<'_>)) -> bool {
        if id >= self.n {
            return false;
        }
        let desc = &self.descs[id];
        let bounds = (id < GEOMETRY_NODES).then(|| {
            let col = i32::try_from(id % 32).unwrap_or(0);
            let row = i32::try_from(id / 32).unwrap_or(0);
            [col * 40, row * 24, 30, 18]
        });
        let info = NodeInfo {
            role: self.roles[id],
            sem_flags: 0b10101,
            struct_flags: 0b11,
            struct_known: true,
            name: Some(&self.names[id]),
            description: (!desc.is_empty()).then_some(desc.as_str()),
            text: Some(&self.texts[id]),
            bounds,
            sem_rev: u32::try_from(id % 1000).unwrap_or(0) + 1,
            secret: false,
        };
        f(&info);
        true
    }

    fn role(&self, id: usize) -> Option<u16> {
        self.roles.get(id).copied()
    }

    fn relations(&self, _id: usize, _f: &mut dyn FnMut(EdgeKind, usize)) {}

    fn app(&self) -> AppStableId {
        AppStableId::from_name("bench.app")
    }

    fn toolkit(&self) -> u8 {
        1
    }

    fn privacy(&self) -> Privacy {
        Privacy::default()
    }

    fn revision(&self) -> u64 {
        7
    }
}

fn run(n: usize, iters: usize) -> GraphSnapshot {
    let tree = Tree::new(n);
    let keys = GraphKeys::from_parts([1; 16], [2; 16]);
    let meta = GraphMeta::new(tree.app(), tree.toolkit(), false);
    let _ = meta;
    let limits = GraphLimits {
        max_nodes: n,
        include_geometry: true,
    };
    let mut times = Vec::with_capacity(iters);
    let mut last = None;
    for i in 0..iters {
        let t = Instant::now();
        let snap = build_snapshot(&tree, GraphScope::Desktop, limits, keys, Epoch(1));
        let ns = t.elapsed().as_nanos();
        if i >= 2 {
            times.push(ns);
        }
        last = Some(snap);
    }
    let last = last.unwrap();
    times.sort_unstable();
    let best = times.first().copied().unwrap_or(0) as f64 / 1e6;
    let median = times[times.len() / 2] as f64 / 1e6;
    let p99 = times[(times.len().saturating_sub(1) * 99) / 100] as f64 / 1e6;
    println!(
        "n={n} nodes={} edges={} best={best:.3}ms median={median:.3}ms p99={p99:.3}ms",
        last.node_count(),
        last.edge_count()
    );
    last
}

fn main() {
    let _ = Arc::new(());
    let s10 = run(10_000, 30);
    assert_eq!(s10.node_count(), 10_000);
    assert!(s10.edge_count() > 10_000);
    let s100 = run(100_000, 12);
    assert_eq!(s100.node_count(), 100_000);
    assert!(s100.edge_count() > 100_000);
}
