// SPDX-License-Identifier: GPL-3.0-or-later
//! ADR-0030 M-1: set-rank queries and updates on a large document with one large list.
//!
//! A synthetic page of about 100k nodes plus one list of `--items` items (default 10 000 and
//! 100 000), each item a `ListItem` with a link and a text run, behind a wrapper `div` for every
//! other item (the React shape). Measures `list_rank` / `list_count` / `list_kth` per call, and
//! the update path: an item inserted at the head, removed again, a role patch on an item, and a
//! role toggle of the list itself (10k children, one weight change).
//!
//! Run: `cargo bench -p gorca-doc --bench list_rank -- [--items 10000,100000] [--out DIR]`
//! (`--out` must be an absolute path: cargo runs benches in the crate directory).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::print_stdout,
    clippy::unwrap_used,
    clippy::expect_used
)]

use std::fmt::Write as _;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use gorca_doc::web::synth::{self, Rng};
use gorca_doc::web::{DocNodeId, DocOp, NodeSpec, PropsPatch, SubtreeSpec, WebDoc};
use gorca_model::sem::SemRole;

fn pct(sorted: &[u64], q: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[((sorted.len() as f64 - 1.0) * q).round() as usize]
}

fn overhead() -> u64 {
    let mut v: Vec<u64> = (0..20_000)
        .map(|_| {
            let t = Instant::now();
            black_box(());
            t.elapsed().as_nanos() as u64
        })
        .collect();
    v.sort_unstable();
    v[v.len() / 2]
}

struct Row {
    name: String,
    p50: u64,
    p99: u64,
    max: u64,
}

fn run(name: &str, n: usize, over: u64, mut f: impl FnMut(usize)) -> Row {
    for i in 0..n.min(2000) {
        f(i);
    }
    let mut ns = Vec::with_capacity(n);
    for i in 0..n {
        let t = Instant::now();
        f(i);
        ns.push((t.elapsed().as_nanos() as u64).saturating_sub(over));
    }
    ns.sort_unstable();
    Row {
        name: name.to_owned(),
        p50: pct(&ns, 0.5),
        p99: pct(&ns, 0.99),
        max: ns.last().copied().unwrap_or(0),
    }
}

fn item(i: usize, wrap: bool) -> SubtreeSpec {
    let li = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::ListItem).sig(i as u64),
        vec![
            SubtreeSpec::with_children(
                NodeSpec::new(SemRole::Link),
                vec![SubtreeSpec::leaf(
                    NodeSpec::new(SemRole::StaticText).text("row"),
                )],
            ),
            SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).text("text")),
        ],
    );
    if wrap {
        SubtreeSpec::with_children(NodeSpec::new(SemRole::Generic), vec![li])
    } else {
        li
    }
}

fn build(items: usize) -> (WebDoc, DocNodeId) {
    let mut doc = WebDoc::new(1);
    let page = synth::page(100_000, 7);
    let out = doc
        .apply(&DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(page),
        })
        .expect("page");
    let root = out.created[0];
    let kids: Vec<SubtreeSpec> = (0..items).map(|i| item(i, i % 2 == 0)).collect();
    let list = SubtreeSpec::with_children(NodeSpec::new(SemRole::List), kids);
    // In the middle of the document, so that the treap is not degenerate for the list.
    let kids_of_root: Vec<DocNodeId> = doc.children(root).collect();
    let before = kids_of_root.get(kids_of_root.len() / 2).copied();
    let out = doc
        .apply(&DocOp::InsertSubtree {
            parent: Some(root),
            before,
            subtree: Arc::new(list),
        })
        .expect("list");
    (doc, out.created[0])
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let sizes: Vec<usize> = arg("--items")
        .unwrap_or_else(|| "10000,100000".into())
        .split(',')
        .filter_map(|s| s.parse().ok())
        .collect();
    let over = overhead();
    let mut md = String::new();
    for items in sizes {
        let (mut doc, list) = build(items);
        doc.validate().expect("valid");
        let mut rng = Rng::new(3);
        let members: Vec<DocNodeId> = doc
            .subtree(list)
            .filter(|id| doc.list_rank(*id).is_some())
            .collect();
        assert_eq!(members.len(), items);
        let picks: Vec<DocNodeId> = (0..4096)
            .map(|_| members[rng.below(members.len())])
            .collect();
        let ks: Vec<u32> = (0..4096).map(|_| rng.below(items) as u32).collect();
        let mut rows = Vec::new();
        rows.push(run("list_rank (item p of n)", 200_000, over, |i| {
            black_box(doc.list_rank(picks[i % picks.len()]));
        }));
        rows.push(run("list_count (n)", 200_000, over, |_| {
            black_box(doc.list_count(list));
        }));
        rows.push(run("list_kth", 200_000, over, |i| {
            black_box(doc.list_kth(list, ks[i % ks.len()]));
        }));
        rows.push(run(
            "rank + count + 2 neighbours (RL-1 key path)",
            100_000,
            over,
            |i| {
                let x = picks[i % picks.len()];
                if let Some((l, p)) = doc.list_rank(x) {
                    black_box(doc.list_count(l));
                    black_box(doc.list_kth(l, p.saturating_sub(2)));
                    black_box(doc.list_kth(l, p));
                }
            },
        ));
        // Updates: insert at the head and remove it again (the doc does not grow).
        let first = doc.children(list).next();
        let mut inserted: Option<DocNodeId> = None;
        rows.push(run("insert item at list head", 4000, over, |i| {
            let op = DocOp::InsertSubtree {
                parent: Some(list),
                before: doc.children(list).next(),
                subtree: Arc::new(item(i, false)),
            };
            let out = doc.apply(&op).expect("insert");
            inserted = out.created.first().copied();
        }));
        let _ = first;
        rows.push(run("remove item (detach + reap)", 4000, over, |_| {
            if let Some(id) = doc.children(list).next() {
                doc.apply(&DocOp::RemoveSubtree { id }).expect("remove");
                doc.apply(&DocOp::Reap { id: Some(id) }).expect("reap");
            }
        }));
        let _ = inserted;
        let targets: Vec<DocNodeId> = (0..2000)
            .map(|_| members[rng.below(members.len())])
            .filter(|id| doc.is_attached(*id))
            .collect();
        rows.push(run("role patch item -> generic -> item", 4000, over, |i| {
            let id = targets[(i / 2) % targets.len()];
            let role = if i % 2 == 0 {
                SemRole::Generic
            } else {
                SemRole::ListItem
            };
            doc.apply(&DocOp::SetProps {
                id,
                patch: PropsPatch {
                    role: Some(role),
                    ..PropsPatch::default()
                },
            })
            .expect("patch");
        }));
        rows.push(run(
            "role toggle of the list itself (all items)",
            400,
            over,
            |i| {
                let role = if i % 2 == 0 {
                    SemRole::Generic
                } else {
                    SemRole::List
                };
                doc.apply(&DocOp::SetProps {
                    id: list,
                    patch: PropsPatch {
                        role: Some(role),
                        ..PropsPatch::default()
                    },
                })
                .expect("patch");
            },
        ));
        doc.validate().expect("valid after the run");
        let _ = writeln!(
            md,
            "\n### list of {items} items, {} nodes in the document\n\n| operation | p50 | p99 | max |\n|---|---|---|---|",
            doc.len()
        );
        for r in &rows {
            let _ = writeln!(
                md,
                "| {} | {} ns | {} ns | {} ns |",
                r.name, r.p50, r.p99, r.max
            );
        }
    }
    println!("{md}");
    if let Some(dir) = arg("--out") {
        std::fs::create_dir_all(&dir).expect("out dir");
        std::fs::write(format!("{dir}/list_rank.md"), &md).expect("write");
    }
}
