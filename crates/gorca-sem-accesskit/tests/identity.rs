#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::single_range_in_vec_init,
    clippy::reversed_empty_ranges,
    clippy::cast_possible_truncation,
    clippy::default_trait_access,
    clippy::assertions_on_constants
)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! N-3 identity, text-run flattening and cursor anchoring conformance tests (ADR-0014 section 5).

mod common;

use common::*;
use gorca_model::LocalId;
use gorca_sem_accesskit::{
    APP_ROOT_LOCAL, CursorAnchor, DerivedEvent, NodeChangeKind, NodeId, NodeUpdate,
    STATE_FOCUSABLE, TextData, TextDiff, TextRun, TreeId, TreeState, TreeUpdate, clamp_offset,
    flatten_text_runs, run_starts, scalar_count,
};

fn full_update(tree: u64, root: u64, nodes: Vec<NodeUpdate>, focus: Option<u64>) -> TreeUpdate {
    let mut u = TreeUpdate::new(Some(tree_info(tree, root, true)), nodes);
    u.focus = focus.map(NodeId);
    u
}

fn node(id: u64, role: &str) -> NodeUpdate {
    NodeUpdate::new(NodeId(id), role)
}

#[test]
fn n3_text_container_identity_and_caret_anchor_survive_prepended_runs() {
    let mut text = flatten_text_runs(&[
        TextRun::Text("Hi ".into()),
        TextRun::Object,
        TextRun::Text("end".into()),
    ]);
    assert_eq!(text.value, "Hi \u{FFFC}end");
    assert_eq!(text.scalar_len(), 7);
    assert_eq!(text.word_starts.as_deref(), Some(&[0, 3, 4][..]));
    text.caret = Some(5);
    text.selections = vec![0..2];

    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    let mut para = node(2, "paragraph");
    para.text = Some(text);
    st.apply(&full_update(7, 1, vec![root, para], Some(2)), &limits())
        .expect("first");
    let old_view = st.node(TreeId(7), NodeId(2)).expect("paragraph");
    assert_eq!(old_view.local, LocalId(2));
    assert_eq!(
        old_view.anchor(5),
        Some(CursorAnchor {
            container: LocalId(2),
            offset: 5
        })
    );
    assert_eq!(old_view.anchor(999).expect("anchor").offset, 7);
    let old_value = old_view.text.expect("text").value.clone();

    let mut new_text = flatten_text_runs(&[
        TextRun::Text("New ".into()),
        TextRun::Text("Hi ".into()),
        TextRun::Object,
        TextRun::Text("end".into()),
    ]);
    assert_eq!(new_text.value, "New Hi \u{FFFC}end");
    assert_eq!(new_text.scalar_len(), 11);
    assert_eq!(new_text.word_starts.as_deref(), Some(&[0, 4, 7, 8][..]));
    new_text.caret = Some(9);
    new_text.selections = vec![4..6];
    let new_value = new_text.value.clone();
    let mut para2 = node(2, "paragraph");
    para2.text = Some(new_text);
    let mut inc = TreeUpdate::new(None, vec![para2]);
    inc.focus = Some(NodeId(2));
    let applied = st.apply(&inc, &limits()).expect("prepend");
    assert_eq!(
        applied.events,
        vec![
            DerivedEvent::TextChanged {
                node: LocalId(2),
                delta: TextDiff::Insert {
                    offset: 0,
                    text: "New ".into()
                }
            },
            DerivedEvent::CaretMoved {
                node: LocalId(2),
                offset: 9
            },
            DerivedEvent::SelectionChanged { node: LocalId(2) },
        ]
    );
    assert!(
        !applied
            .events
            .iter()
            .any(|e| matches!(e, DerivedEvent::FocusChanged { .. }))
    );
    assert_eq!(applied.focus_local, Some(LocalId(2)));
    let view = st.node(TreeId(7), NodeId(2)).expect("paragraph");
    assert_eq!(view.local, LocalId(2), "container identity is stable");
    assert_eq!(st.local_of(TreeId(7), NodeId(2)), Some(LocalId(2)));
    assert_eq!(st.pair_of(LocalId(2)), Some((TreeId(7), NodeId(2))));
    assert_eq!(
        view.anchor(9),
        Some(CursorAnchor {
            container: LocalId(2),
            offset: 9
        })
    );
    assert_eq!(view.anchor(999).expect("anchor").offset, 11);
    let delta = match applied.events.first() {
        Some(DerivedEvent::TextChanged { delta, .. }) => delta,
        other => panic!("expected TextChanged, got {other:?}"),
    };
    assert_eq!(delta.apply(&old_value).as_deref(), Some(new_value.as_str()));
}

#[test]
fn n3_removed_pair_readded_gets_a_fresh_serial_and_never_revives() {
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    st.apply(
        &full_update(1, 1, vec![root, node(2, "button")], Some(2)),
        &limits(),
    )
    .expect("first");
    assert_eq!(st.local_of(TreeId(1), NodeId(2)), Some(LocalId(2)));

    let root2 = node(1, "window");
    let mut remove = TreeUpdate::new(None, vec![root2]);
    remove.removed = vec![NodeId(2)];
    st.apply(&remove, &limits()).expect("remove");
    assert_eq!(st.local_of(TreeId(1), NodeId(2)), None);
    assert_eq!(st.pair_of(LocalId(2)), None);
    assert_eq!(st.focus(TreeId(1)), None);

    let mut root3 = node(1, "window");
    root3.children = vec![NodeId(2)];
    let mut back = node(2, "button");
    back.label = Some("Back".into());
    let applied = st
        .apply(&full_update(1, 1, vec![root3, back], Some(2)), &limits())
        .expect("re-add");
    assert_eq!(
        applied.events,
        vec![
            DerivedEvent::ChildrenChanged { node: LocalId(1) },
            DerivedEvent::FocusChanged {
                tree: TreeId(1),
                node: Some(LocalId(3))
            },
        ]
    );
    assert_eq!(applied.nodes.len(), 2);
    assert_eq!(applied.nodes[0].changed, gorca_model::PropMask::CHILDREN);
    assert_eq!(applied.nodes[1].id, NodeId(2));
    assert_eq!(applied.nodes[1].local, LocalId(3));
    assert_eq!(applied.nodes[1].kind, NodeChangeKind::Added);
    assert_eq!(applied.nodes[1].changed, gorca_model::PropMask::ALL);
    assert_eq!(applied.nodes[1].parent, Some(LocalId(1)));
    let view = st.node(TreeId(1), NodeId(2)).expect("readded");
    assert_eq!(view.local, LocalId(3));
    assert_ne!(view.local, LocalId(2), "a removed pair is never revived");
    assert_ne!(view.local, APP_ROOT_LOCAL);
    assert_eq!(st.pair_of(LocalId(3)), Some((TreeId(1), NodeId(2))));
    assert_eq!(st.pair_of(LocalId(2)), None);
    assert_eq!(st.local_of(TreeId(1), NodeId(1)), Some(LocalId(1)));
    assert_eq!(applied.focus_local, Some(LocalId(3)));
}

#[test]
fn n3_same_node_ids_in_another_tree_or_later_tree_lifetime_are_distinct() {
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    st.apply(
        &full_update(1, 1, vec![root.clone(), node(2, "button")], None),
        &limits(),
    )
    .expect("tree 1");
    assert_eq!(st.local_of(TreeId(1), NodeId(1)), Some(LocalId(1)));
    assert_eq!(st.local_of(TreeId(1), NodeId(2)), Some(LocalId(2)));

    st.apply(
        &full_update(2, 1, vec![root.clone(), node(2, "button")], None),
        &limits(),
    )
    .expect("tree 2");
    assert_eq!(st.local_of(TreeId(2), NodeId(1)), Some(LocalId(3)));
    assert_eq!(st.local_of(TreeId(2), NodeId(2)), Some(LocalId(4)));
    assert_eq!(st.local_of(TreeId(1), NodeId(1)), Some(LocalId(1)));
    assert_eq!(
        st.node_by_local(LocalId(3)).expect("t2 root").tree,
        TreeId(2)
    );

    let removal = st.remove_tree(TreeId(1));
    assert_eq!(removal.nodes.len(), 2);
    st.apply(
        &full_update(1, 1, vec![root, node(2, "button")], None),
        &limits(),
    )
    .expect("tree 1 again");
    assert_eq!(st.local_of(TreeId(1), NodeId(1)), Some(LocalId(5)));
    assert_eq!(st.local_of(TreeId(1), NodeId(2)), Some(LocalId(6)));
    assert_eq!(st.pair_of(LocalId(1)), None);
    assert_eq!(st.pair_of(LocalId(2)), None);
}

#[test]
fn text_runs_fixture_is_a_container_with_scalar_offsets_and_clamped_caret() {
    let u = fixture_update("text_runs.json");
    let mut st = TreeState::new();
    st.apply(&u, &limits()).expect("fixture");
    assert_eq!(st.root(TreeId(7)), Some(NodeId(1)));
    assert_eq!(st.focus(TreeId(7)), Some(NodeId(2)));
    let view = st.node(TreeId(7), NodeId(2)).expect("paragraph");
    assert_eq!(view.role, "paragraph");
    assert_eq!(view.local, LocalId(2));
    assert!(view.is_tree_focus);
    assert_eq!(view.children.len(), 0, "text runs are never child nodes");
    let text = view.text.expect("text");
    assert_eq!(text.value, "Hi \u{1F600}\u{FFFC}end");
    assert_eq!(text.scalar_len(), 8);
    assert_eq!(text.word_starts.as_deref(), Some(&[0, 3, 5][..]));
    assert_eq!(text.clamped_caret(), Some(5));
    assert_eq!(text.selections, vec![0..2]);
    assert_eq!(
        view.anchor(5),
        Some(CursorAnchor {
            container: LocalId(2),
            offset: 5
        })
    );
    assert_eq!(view.anchor(99).expect("anchor").offset, 8);
    assert!(st.node(TreeId(7), NodeId(1)).expect("root").text.is_none());

    let runs = [
        TextRun::Text("Hi \u{1F600}".into()),
        TextRun::Object,
        TextRun::Text("end".into()),
    ];
    assert_eq!(run_starts(&runs), vec![0, 4, 5]);
    assert_eq!(scalar_count("\u{1F600}"), 1);
    assert_eq!(clamp_offset(99, 8), 8);
    assert_eq!(flatten_text_runs(&runs).value, text.value);

    let mut update_node = node(2, "paragraph");
    update_node.states = STATE_FOCUSABLE;
    update_node.text = Some(TextData {
        value: text.value.clone(),
        word_starts: Some(vec![0, 3, 5]),
        caret: Some(99),
        selections: vec![0..2],
        lines: None,
    });
    let mut inc = TreeUpdate::new(None, vec![update_node]);
    inc.focus = Some(NodeId(2));
    let applied = st.apply(&inc, &limits()).expect("caret clamp");
    assert_eq!(
        applied.events,
        vec![DerivedEvent::CaretMoved {
            node: LocalId(2),
            offset: 8
        }]
    );
    assert_eq!(applied.stats.clamped_offsets, 1);
    assert_eq!(applied.nodes.len(), 1);
    assert!(applied.nodes[0].changed.is_empty());
    let view = st.node(TreeId(7), NodeId(2)).expect("paragraph");
    assert_eq!(view.local, LocalId(2));
    assert_eq!(view.text.expect("text").caret, Some(8));
}

#[test]
fn identity_assignment_is_deterministic_across_fresh_states() {
    let u = fixture_update("window.json");
    let lim = limits();
    let mut a = TreeState::new();
    let mut b = TreeState::new();
    let applied_a = a.apply(&u, &lim).expect("a");
    let applied_b = b.apply(&u, &lim).expect("b");
    assert_eq!(applied_a, applied_b);
    for id in [1u64, 2, 3, 4] {
        assert_eq!(
            a.local_of(TreeId(1), NodeId(id)),
            b.local_of(TreeId(1), NodeId(id))
        );
        let va = a.node(TreeId(1), NodeId(id)).expect("a node");
        let vb = b.node(TreeId(1), NodeId(id)).expect("b node");
        assert_eq!(va.local, vb.local);
        assert_eq!(va.role, vb.role);
    }
    assert_eq!(a.local_of(TreeId(1), NodeId(1)), Some(LocalId(1)));
    assert_eq!(a.local_of(TreeId(1), NodeId(4)), Some(LocalId(4)));
}
