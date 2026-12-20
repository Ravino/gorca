// SPDX-License-Identifier: GPL-3.0-or-later
//! Review probe (ADR-0030 LP-b): weight maintenance for `SetProps` on nodes inside a defunct
//! (detached) subtree, a path the random suite never takes (it patches attached nodes only).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use gorca_doc::web::synth::Rng;
use gorca_doc::web::{DocNodeId, DocOp, NodeFlags, NodeSpec, PropsPatch, SubtreeSpec, WebDoc};
use gorca_model::sem::SemRole;

fn n(role: SemRole, kids: Vec<SubtreeSpec>) -> SubtreeSpec {
    SubtreeSpec::with_children(NodeSpec::new(role), kids)
}

#[test]
fn probe_patches_inside_a_detached_subtree_keep_the_weights() {
    for seed in 0..200u64 {
        let mut rng = Rng::new(seed + 7);
        let mut d = WebDoc::new(seed);
        let root = d
            .apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(SubtreeSpec::leaf(NodeSpec::new(SemRole::Document))),
            })
            .unwrap()
            .created[0];
        let outer = d
            .apply(&DocOp::InsertSubtree {
                parent: Some(root),
                before: None,
                subtree: Arc::new(n(SemRole::List, vec![])),
            })
            .unwrap()
            .created[0];
        // A piece: generic > [item, generic > [item, list > [item, item]], item]
        let piece = d
            .apply(&DocOp::InsertSubtree {
                parent: Some(outer),
                before: None,
                subtree: Arc::new(n(
                    SemRole::Generic,
                    vec![
                        n(SemRole::ListItem, vec![]),
                        n(
                            SemRole::Generic,
                            vec![
                                n(SemRole::ListItem, vec![]),
                                n(
                                    SemRole::List,
                                    vec![
                                        n(SemRole::ListItem, vec![]),
                                        n(SemRole::ListItem, vec![]),
                                    ],
                                ),
                            ],
                        ),
                        n(SemRole::ListItem, vec![]),
                    ],
                )),
            })
            .unwrap()
            .created;
        let top = piece[0];
        d.apply(&DocOp::RemoveSubtree { id: top }).unwrap();
        d.validate().unwrap();
        // Patch random nodes of the detached piece (roles and hide).
        for _ in 0..12 {
            let x: DocNodeId = piece[rng.below(piece.len())];
            let patch = if rng.below(3) == 0 {
                let cur = d.node(x).map_or(NodeFlags::NONE, |v| v.flags);
                PropsPatch {
                    flags: Some(NodeFlags(cur.0 ^ NodeFlags::HIDDEN.0)),
                    ..PropsPatch::default()
                }
            } else {
                let r = [SemRole::ListItem, SemRole::List, SemRole::Generic][rng.below(3)];
                PropsPatch {
                    role: Some(r),
                    ..PropsPatch::default()
                }
            };
            d.apply(&DocOp::SetProps { id: x, patch }).unwrap();
            d.validate()
                .unwrap_or_else(|e| panic!("seed {seed} detached: {e}"));
        }
        d.apply(&DocOp::AttachSubtree {
            id: top,
            parent: outer,
            before: None,
        })
        .unwrap();
        d.validate()
            .unwrap_or_else(|e| panic!("seed {seed} reattached: {e}"));
        // The outer list's count equals a recount over the tree.
        let mut want = 0u32;
        for id in d.subtree(outer).skip(1) {
            if d.list_rank(id).is_some_and(|(o, _)| o == outer) {
                want += 1;
            }
        }
        assert_eq!(d.list_count(outer), Some(want), "seed {seed}");
    }
}
