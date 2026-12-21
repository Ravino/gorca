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
//! Diff, event derivation, multi-tree handling and V-11 tree removal (ADR-0014 section 4.4).

mod common;

use common::*;
use gorca_model::{LocalId, PropMask, event::Politeness};
use gorca_sem_accesskit::{
    APP_ROOT_LOCAL, ApplyStats, DerivedEvent, LivePoliteness, LiveProps, LiveRelevant,
    NodeChangeKind, NodeId, NodeUpdate, RectF, RemoveReason, STATE_FOCUSABLE, TextData, TextDiff,
    TreeId, TreeState, TreeUpdate, ValueData, validate,
};

fn full_update(tree: u64, root: u64, nodes: Vec<NodeUpdate>) -> TreeUpdate {
    TreeUpdate::new(Some(tree_info(tree, root, true)), nodes)
}

fn node(id: u64, role: &str) -> NodeUpdate {
    NodeUpdate::new(NodeId(id), role)
}

#[test]
fn full_update_emits_tree_added_synthetic_root_and_added_node_changes() {
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    let child = node(2, "button");
    let applied = st
        .apply(&full_update(1, 1, vec![root, child]), &limits())
        .expect("full");
    assert!(applied.full);
    assert_eq!(applied.tree, TreeId(1));
    assert_eq!(applied.root, NodeId(1));
    assert_eq!(applied.root_local, LocalId(1));
    assert_eq!(applied.focus, None);
    assert_eq!(applied.focus_local, None);
    assert_eq!(
        applied.events,
        vec![
            DerivedEvent::TreeAdded {
                tree: TreeId(1),
                root: LocalId(1)
            },
            DerivedEvent::ChildrenChanged {
                node: APP_ROOT_LOCAL
            },
        ]
    );
    assert_eq!(applied.nodes.len(), 2);
    assert_eq!(applied.nodes[0].id, NodeId(1));
    assert_eq!(applied.nodes[0].local, LocalId(1));
    assert_eq!(applied.nodes[0].kind, NodeChangeKind::Added);
    assert_eq!(applied.nodes[0].changed, PropMask::ALL);
    assert_eq!(applied.nodes[0].parent, None);
    assert_eq!(applied.nodes[0].old_parent, None);
    assert_eq!(applied.nodes[1].id, NodeId(2));
    assert_eq!(applied.nodes[1].local, LocalId(2));
    assert_eq!(applied.nodes[1].parent, Some(LocalId(1)));
    assert_eq!(
        applied.stats,
        ApplyStats {
            nodes_added: 2,
            ..ApplyStats::default()
        }
    );
    assert!(applied.removed.is_empty());
    assert_eq!(st.node_count(TreeId(1)), 2);
    assert_eq!(st.root(TreeId(1)), Some(NodeId(1)));
    assert_eq!(st.focus(TreeId(1)), None);
    assert_eq!(st.active_tree(), Some(TreeId(1)));
    assert_eq!(
        st.node(TreeId(1), NodeId(2)).expect("child").parent,
        Some(NodeId(1))
    );
    assert_eq!(
        st.node_by_local(LocalId(2)).expect("by local").id,
        NodeId(2)
    );
}

#[test]
fn focus_only_update_reports_focus_changed_without_property_churn() {
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    st.apply(&full_update(1, 1, vec![root, node(2, "button")]), &limits())
        .expect("first");

    let mut focus_on = TreeUpdate::new(None, vec![]);
    focus_on.focus = Some(NodeId(2));
    let applied = st.apply(&focus_on, &limits()).expect("focus on");
    assert_eq!(
        applied.events,
        vec![DerivedEvent::FocusChanged {
            tree: TreeId(1),
            node: Some(LocalId(2))
        }]
    );
    assert!(applied.nodes.is_empty());
    assert!(applied.removed.is_empty());
    assert_eq!(applied.stats, ApplyStats::default());
    assert_eq!(applied.focus, Some(NodeId(2)));
    assert_eq!(applied.focus_local, Some(LocalId(2)));
    assert_eq!(st.focus(TreeId(1)), Some(NodeId(2)));

    let focus_off = TreeUpdate::new(None, vec![]);
    let applied = st.apply(&focus_off, &limits()).expect("focus off");
    assert_eq!(
        applied.events,
        vec![DerivedEvent::FocusChanged {
            tree: TreeId(1),
            node: None
        }]
    );
    assert!(applied.nodes.is_empty());
    assert_eq!(applied.focus_local, None);
    assert_eq!(st.focus(TreeId(1)), None);
}

#[test]
fn moving_a_node_keeps_local_ids_and_emits_children_and_parent_events() {
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2), NodeId(3)];
    st.apply(
        &full_update(1, 1, vec![root, node(2, "group"), node(3, "button")]),
        &limits(),
    )
    .expect("first");
    assert_eq!(st.local_of(TreeId(1), NodeId(3)), Some(LocalId(3)));

    let mut root2 = node(1, "window");
    root2.children = vec![NodeId(2)];
    let mut group2 = node(2, "group");
    group2.children = vec![NodeId(3)];
    let applied = st
        .apply(&TreeUpdate::new(None, vec![root2, group2]), &limits())
        .expect("move");
    assert_eq!(
        applied.events,
        vec![
            DerivedEvent::ChildrenChanged { node: LocalId(1) },
            DerivedEvent::ChildrenChanged { node: LocalId(2) },
            DerivedEvent::PropertiesChanged {
                node: LocalId(3),
                mask: PropMask::PARENT
            },
        ]
    );
    assert_eq!(applied.nodes.len(), 3);
    assert_eq!(applied.nodes[0].changed, PropMask::CHILDREN);
    assert_eq!(applied.nodes[1].changed, PropMask::CHILDREN);
    assert_eq!(applied.nodes[2].id, NodeId(3));
    assert_eq!(applied.nodes[2].local, LocalId(3));
    assert_eq!(applied.nodes[2].changed, PropMask::PARENT);
    assert_eq!(applied.nodes[2].parent, Some(LocalId(2)));
    assert_eq!(applied.nodes[2].old_parent, Some(LocalId(1)));
    assert_eq!(applied.stats.nodes_updated, 3);
    assert_eq!(st.local_of(TreeId(1), NodeId(3)), Some(LocalId(3)));
    assert_eq!(st.pair_of(LocalId(3)), Some((TreeId(1), NodeId(3))));
    assert_eq!(
        st.node(TreeId(1), NodeId(3)).expect("moved").parent,
        Some(NodeId(2))
    );
}

#[test]
fn explicit_removal_tombstones_and_emits_one_children_change() {
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2), NodeId(3)];
    st.apply(
        &full_update(1, 1, vec![root, node(2, "button"), node(3, "button")]),
        &limits(),
    )
    .expect("first");
    let mut root2 = node(1, "window");
    root2.children = vec![NodeId(2)];
    let mut inc = TreeUpdate::new(None, vec![root2]);
    inc.removed = vec![NodeId(3)];
    let applied = st.apply(&inc, &limits()).expect("remove");
    assert_eq!(
        applied.events,
        vec![
            DerivedEvent::ChildrenChanged { node: LocalId(1) },
            DerivedEvent::NodeRemoved { node: LocalId(3) },
        ]
    );
    assert_eq!(applied.removed.len(), 1);
    let r = applied.removed[0];
    assert_eq!(r.tree, TreeId(1));
    assert_eq!(r.id, NodeId(3));
    assert_eq!(r.local, LocalId(3));
    assert_eq!(r.parent, Some(LocalId(1)));
    assert_eq!(r.reason, RemoveReason::Explicit);
    assert_eq!(applied.stats.nodes_updated, 1);
    assert_eq!(applied.stats.nodes_removed, 1);
    assert!(st.node(TreeId(1), NodeId(3)).is_none());
    assert!(st.pair_of(LocalId(3)).is_none());
}

#[test]
fn removing_the_focused_node_clears_tree_focus() {
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    let mut first = full_update(1, 1, vec![root, node(2, "button")]);
    first.focus = Some(NodeId(2));
    st.apply(&first, &limits()).expect("first");
    assert_eq!(st.focus(TreeId(1)), Some(NodeId(2)));

    let root2 = node(1, "window");
    let mut inc = TreeUpdate::new(None, vec![root2]);
    inc.removed = vec![NodeId(2)];
    let applied = st.apply(&inc, &limits()).expect("remove focused");
    assert_eq!(
        applied.events,
        vec![
            DerivedEvent::ChildrenChanged { node: LocalId(1) },
            DerivedEvent::NodeRemoved { node: LocalId(2) },
            DerivedEvent::FocusChanged {
                tree: TreeId(1),
                node: None
            },
        ]
    );
    assert_eq!(applied.focus, None);
    assert_eq!(applied.focus_local, None);
    assert_eq!(st.focus(TreeId(1)), None);
}

#[test]
fn full_update_tombstones_missing_nodes_with_full_replace() {
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2), NodeId(3)];
    st.apply(
        &full_update(1, 1, vec![root, node(2, "button"), node(3, "button")]),
        &limits(),
    )
    .expect("first");
    let mut root2 = node(1, "window");
    root2.children = vec![NodeId(2)];
    let applied = st
        .apply(
            &full_update(1, 1, vec![root2, node(2, "button")]),
            &limits(),
        )
        .expect("full replace");
    assert!(applied.full);
    assert_eq!(
        applied.events,
        vec![
            DerivedEvent::ChildrenChanged { node: LocalId(1) },
            DerivedEvent::NodeRemoved { node: LocalId(3) },
        ]
    );
    assert_eq!(applied.removed.len(), 1);
    assert_eq!(applied.removed[0].id, NodeId(3));
    assert_eq!(applied.removed[0].reason, RemoveReason::FullReplace);
    assert_eq!(applied.stats.nodes_removed, 1);
    assert_eq!(st.local_of(TreeId(1), NodeId(1)), Some(LocalId(1)));
    assert_eq!(st.local_of(TreeId(1), NodeId(2)), Some(LocalId(2)));
    assert_eq!(st.node_count(TreeId(1)), 2);
}

#[test]
fn properties_text_caret_selection_and_announcement_events_are_derived() {
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2), NodeId(3)];
    let mut para = node(2, "paragraph");
    para.text = Some(TextData {
        value: "hello".into(),
        caret: Some(2),
        ..TextData::default()
    });
    let mut status = node(3, "status");
    status.label = Some("Ready".into());
    let live = LiveProps {
        politeness: LivePoliteness::Polite,
        atomic: false,
        relevant: LiveRelevant::default(),
        root: true,
    };
    status.props.live = Some(live);
    st.apply(&full_update(1, 1, vec![root, para, status]), &limits())
        .expect("first");

    let mut para2 = node(2, "paragraph");
    para2.label = Some("Title".into());
    para2.description = Some("Desc".into());
    para2.states = STATE_FOCUSABLE;
    para2.value = Some(ValueData::Text("v".into()));
    para2.bounds = Some(RectF {
        x: 0.0,
        y: 0.0,
        w: 100.0,
        h: 20.0,
    });
    para2.actions = vec!["click".into()];
    para2.props.placeholder = Some("ph".into());
    para2.accessible_id = Some("p2".into());
    para2.text = Some(TextData {
        value: "hello world".into(),
        caret: Some(5),
        selections: vec![0..2],
        ..TextData::default()
    });
    let applied = st
        .apply(&TreeUpdate::new(None, vec![para2]), &limits())
        .expect("properties");
    let expected_mask = PropMask::NAME
        | PropMask::DESCRIPTION
        | PropMask::STATES
        | PropMask::VALUE
        | PropMask::BOUNDS
        | PropMask::ATTRS
        | PropMask::ACCESSIBLE_ID;
    assert_eq!(
        applied.events,
        vec![
            DerivedEvent::PropertiesChanged {
                node: LocalId(2),
                mask: expected_mask
            },
            DerivedEvent::TextChanged {
                node: LocalId(2),
                delta: TextDiff::Insert {
                    offset: 5,
                    text: " world".into()
                }
            },
            DerivedEvent::CaretMoved {
                node: LocalId(2),
                offset: 5
            },
            DerivedEvent::SelectionChanged { node: LocalId(2) },
        ]
    );
    assert_eq!(applied.stats.nodes_updated, 1);
    assert_eq!(applied.nodes.len(), 1);
    assert_eq!(applied.nodes[0].changed, expected_mask);

    // A live region label change announces once.
    let mut status2 = node(3, "status");
    status2.label = Some("Updated".into());
    status2.props.live = Some(live);
    let applied = st
        .apply(&TreeUpdate::new(None, vec![status2]), &limits())
        .expect("announce");
    assert_eq!(
        applied.events,
        vec![
            DerivedEvent::PropertiesChanged {
                node: LocalId(3),
                mask: PropMask::NAME
            },
            DerivedEvent::Announcement {
                node: LocalId(3),
                text: "Updated".into(),
                politeness: Politeness::Polite
            },
        ]
    );
    assert_eq!(applied.stats.nodes_updated, 1);

    // A live=off region stays silent on a label change.
    let mut status3 = node(3, "status");
    status3.label = Some("Silent".into());
    status3.props.live = Some(LiveProps {
        politeness: LivePoliteness::Off,
        ..live
    });
    let applied = st
        .apply(&TreeUpdate::new(None, vec![status3]), &limits())
        .expect("silent");
    assert_eq!(
        applied.events,
        vec![DerivedEvent::PropertiesChanged {
            node: LocalId(3),
            mask: PropMask::NAME | PropMask::ATTRS
        }]
    );
}

#[test]
fn multiple_trees_share_the_app_local_serial_space_and_remove_tree_tombstones() {
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    let mut first = full_update(1, 1, vec![root, node(2, "button")]);
    first.focus = Some(NodeId(2));
    st.apply(&first, &limits()).expect("tree 1");

    let mut root10 = node(10, "window");
    root10.children = vec![NodeId(11)];
    let second = full_update(2, 10, vec![root10, node(11, "button")]);
    let applied = st.apply(&second, &limits()).expect("tree 2");
    assert_eq!(
        applied.events,
        vec![
            DerivedEvent::TreeAdded {
                tree: TreeId(2),
                root: LocalId(3)
            },
            DerivedEvent::ChildrenChanged {
                node: APP_ROOT_LOCAL
            },
        ]
    );
    assert_eq!(st.local_of(TreeId(2), NodeId(10)), Some(LocalId(3)));
    assert_eq!(st.local_of(TreeId(2), NodeId(11)), Some(LocalId(4)));
    assert_eq!(st.active_tree(), Some(TreeId(2)));
    assert_eq!(st.node_count_total(), 4);

    // A metadata-less update targets the active tree.
    let mut button11 = node(11, "button");
    button11.label = Some("X".into());
    let applied = st
        .apply(&TreeUpdate::new(None, vec![button11]), &limits())
        .expect("active tree update");
    assert_eq!(
        applied.events,
        vec![DerivedEvent::PropertiesChanged {
            node: LocalId(4),
            mask: PropMask::NAME
        }]
    );

    let removal = st.remove_tree(TreeId(1));
    assert_eq!(removal.tree, TreeId(1));
    assert_eq!(removal.nodes.len(), 2);
    assert_eq!(removal.nodes[0].id, NodeId(1));
    assert_eq!(removal.nodes[0].local, LocalId(1));
    assert_eq!(removal.nodes[0].parent, None);
    assert_eq!(removal.nodes[0].reason, RemoveReason::TreeClosed);
    assert_eq!(removal.nodes[1].id, NodeId(2));
    assert_eq!(removal.nodes[1].local, LocalId(2));
    assert_eq!(removal.nodes[1].parent, Some(LocalId(1)));
    assert_eq!(removal.nodes[1].reason, RemoveReason::TreeClosed);
    assert_eq!(
        removal.events,
        vec![
            DerivedEvent::NodeRemoved { node: LocalId(1) },
            DerivedEvent::NodeRemoved { node: LocalId(2) },
            DerivedEvent::FocusChanged {
                tree: TreeId(1),
                node: None
            },
            DerivedEvent::ChildrenChanged {
                node: APP_ROOT_LOCAL
            },
            DerivedEvent::TreeRemoved { tree: TreeId(1) },
        ]
    );
    assert!(!st.contains_tree(TreeId(1)));
    assert!(st.contains_tree(TreeId(2)));
    assert_eq!(st.node_count_total(), 2);
    assert_eq!(st.local_of(TreeId(1), NodeId(1)), None);
    assert_eq!(st.pair_of(LocalId(1)), None);
    assert_eq!(st.pair_of(LocalId(2)), None);
    assert_eq!(st.pair_of(LocalId(3)), Some((TreeId(2), NodeId(10))));
    assert_eq!(st.active_tree(), Some(TreeId(2)));
    let again = st.remove_tree(TreeId(1));
    assert!(again.nodes.is_empty());
    assert!(again.events.is_empty());
}

#[test]
fn validate_does_not_mutate_and_random_malformed_updates_never_panic() {
    let lim = limits();
    let base = fixture_update("window.json");
    let mut st = TreeState::new();
    st.apply(&base, &lim).expect("base");
    let before_count = st.node_count_total();
    let before_root_label = st
        .node(TreeId(1), NodeId(1))
        .expect("root")
        .label
        .map(str::to_owned);
    let before_local = st.local_of(TreeId(1), NodeId(2));

    let mut node2 = node(2, "button");
    node2.label = Some("Mutated".into());
    let inc = TreeUpdate::new(None, vec![node2]);
    let preview = validate(&st, &inc, &lim).expect("preview");
    assert!(preview.events.iter().any(|e| matches!(
        e,
        DerivedEvent::PropertiesChanged { node, mask }
            if *node == LocalId(2) && mask.contains(PropMask::NAME)
    )));
    assert_eq!(st.node_count_total(), before_count);
    assert_eq!(st.local_of(TreeId(1), NodeId(2)), before_local);
    assert_eq!(
        st.node(TreeId(1), NodeId(1))
            .expect("root")
            .label
            .map(str::to_owned),
        before_root_label
    );
    assert_eq!(
        st.node(TreeId(1), NodeId(2)).expect("button").label,
        Some("Close")
    );
    // The same update applies afterwards.
    st.apply(&inc, &lim).expect("apply");
    assert_eq!(
        st.node(TreeId(1), NodeId(2)).expect("button").label,
        Some("Mutated")
    );

    // Deterministic pseudo-random mutations of a valid fixture must never panic.
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for round in 0..300u64 {
        let mut u = base.clone();
        let pick = next() as usize % 12;
        match pick {
            0 => {
                u.tree = None;
            }
            1 => {
                if let Some(t) = &mut u.tree {
                    t.scale = Some([f64::NAN, 0.0, -1.0, 10_000.0, 1.0][next() as usize % 5]);
                }
            }
            2 => {
                if let Some(t) = &mut u.tree {
                    t.full = false;
                }
            }
            3 => {
                if let Some(t) = &mut u.tree {
                    t.id = TreeId([0, 1, 2, u64::MAX][next() as usize % 4]);
                }
            }
            4 => {
                u.nodes.clear();
            }
            5 => {
                let i = next() as usize % u.nodes.len();
                let n = &mut u.nodes[i];
                n.states = next().wrapping_mul(0x9e37);
                n.label = Some("x".repeat((next() % 40) as usize));
                n.bounds = Some(RectF {
                    x: [f64::NAN, f64::INFINITY, 1.0e30, -3.0][next() as usize % 4],
                    y: 0.0,
                    w: [-1.0, f64::NAN, 20.0][next() as usize % 3],
                    h: 10.0,
                });
            }
            6 => {
                let i = next() as usize % u.nodes.len();
                let n = &mut u.nodes[i];
                n.children = (0..(next() % 5)).map(|_| NodeId(next() % 8)).collect();
            }
            7 => {
                let i = next() as usize % u.nodes.len();
                let n = &mut u.nodes[i];
                n.text = Some(TextData {
                    value: "a\u{1F600}b".into(),
                    word_starts: Some(vec![0, 99]),
                    caret: Some([0, 3, 500][next() as usize % 3]),
                    selections: vec![0..9, 2..1, 1..2],
                    lines: Some(vec![gorca_sem_accesskit::TextLine {
                        range: 4..1,
                        text: "line".into(),
                        bounds: Some(RectF {
                            x: 0.0,
                            y: 0.0,
                            w: -1.0,
                            h: 1.0,
                        }),
                    }]),
                });
            }
            8 => {
                let i = next() as usize % u.nodes.len();
                let n = &mut u.nodes[i];
                n.role = ["", "text_run", "password_input", "unknown_role", "button"]
                    [next() as usize % 5]
                    .into();
                n.actions = vec!["click".into(), "custom:x".into(), "bogus".into()];
            }
            9 => {
                let i = next() as usize % u.nodes.len();
                let n = &mut u.nodes[i];
                n.value = Some(ValueData::Range {
                    current: [f64::NAN, 5.0, -1.0][next() as usize % 3],
                    min: 10.0,
                    max: 0.0,
                    step: Some(-1.0),
                });
                n.props.level = Some(0);
                n.props.pos_in_set = Some(0);
                n.props.row_span = Some(0);
            }
            10 => {
                u.removed = u
                    .nodes
                    .iter()
                    .take((next() % 3) as usize)
                    .map(|n| n.id)
                    .collect();
            }
            _ => {
                u.focus = Some(NodeId(next() % 9));
            }
        }
        let _ = st.apply(&u, &lim);
        let _ = validate(&st, &base, &lim);
        if round % 50 == 0 {
            let _ = format!("{st:?}");
        }
    }
    assert!(st.node_count_total() <= 12);
}

#[test]
fn secret_live_regions_are_withheld_fail_closed() {
    use gorca_sem_accesskit::STATE_MODAL;

    fn status(id: u64, label: &str, live: LiveProps) -> NodeUpdate {
        let mut n = node(id, "status");
        n.label = Some(label.into());
        n.props.live = Some(live);
        n
    }

    let live = LiveProps {
        politeness: LivePoliteness::Polite,
        atomic: false,
        relevant: LiveRelevant::default(),
        root: true,
    };
    let mut st = TreeState::new();
    let mut window = node(1, "window");
    window.children = vec![NodeId(2), NodeId(3), NodeId(6)];
    let mut dialog = node(3, "dialog");
    dialog.label = Some("Sign in".into());
    dialog.states = STATE_MODAL;
    dialog.children = vec![NodeId(4), NodeId(5)];
    let mut password = node(4, "password_input");
    password.label = Some("PW-LABEL".into());
    password.value = Some(ValueData::Text("SUPERSECRET-PW".into()));
    password.text = Some(TextData {
        value: "SUPERSECRET-PW".into(),
        ..TextData::default()
    });
    let mut panel = node(6, "group");
    panel.props.secret = Some(true);
    panel.children = vec![NodeId(7)];
    let update = full_update(
        1,
        1,
        vec![
            window,
            status(2, "safe", live),
            dialog,
            password,
            status(5, "modal-old", live),
            panel,
            status(7, "ancestor-old", live),
        ],
    );
    st.apply(&update, &limits()).expect("base tree");

    // A plain live status still announces.
    let applied = st
        .apply(
            &TreeUpdate::new(None, vec![status(2, "safe-updated", live)]),
            &limits(),
        )
        .expect("plain");
    assert_eq!(applied.stats.announcements_withheld, 0);
    assert!(applied.events.iter().any(|e| matches!(
        e,
        DerivedEvent::Announcement { text, .. } if text == "safe-updated"
    )));

    // X-1: a live password node changing its label/text announces nothing.
    let mut pw2 = node(4, "password_input");
    pw2.label = Some("SUPERSECRET-PW".into());
    pw2.value = Some(ValueData::Text("SUPERSECRET-PW".into()));
    pw2.text = Some(TextData {
        value: "SUPERSECRET-PW".into(),
        ..TextData::default()
    });
    pw2.props.live = Some(live);
    let applied = st
        .apply(&TreeUpdate::new(None, vec![pw2]), &limits())
        .expect("password live");
    assert_eq!(applied.stats.announcements_withheld, 1);
    assert!(!applied.events.iter().any(|e| matches!(
        e,
        DerivedEvent::Announcement { .. } | DerivedEvent::PropertiesChanged { .. }
    ) && format!("{e:?}").contains("SUPERSECRET-PW")));

    // X-6: the modal dialog itself (it contains a password) is withheld too.
    let mut dialog2 = node(3, "dialog");
    dialog2.label = Some("Sign in changed".into());
    dialog2.states = STATE_MODAL;
    dialog2.children = vec![NodeId(4), NodeId(5)];
    dialog2.props.live = Some(live);
    let applied = st
        .apply(&TreeUpdate::new(None, vec![dialog2]), &limits())
        .expect("modal live");
    assert_eq!(applied.stats.announcements_withheld, 1);
    assert!(
        !applied
            .events
            .iter()
            .any(|e| matches!(e, DerivedEvent::Announcement { .. }))
    );

    // X-6: a live descendant of the modal password subtree is withheld.
    let applied = st
        .apply(
            &TreeUpdate::new(None, vec![status(5, "modal-new", live)]),
            &limits(),
        )
        .expect("modal child");
    assert_eq!(applied.stats.announcements_withheld, 1);
    assert!(
        !applied
            .events
            .iter()
            .any(|e| matches!(e, DerivedEvent::Announcement { .. }))
    );

    // X-1: a live descendant of a secret ancestor is withheld.
    let applied = st
        .apply(
            &TreeUpdate::new(None, vec![status(7, "ancestor-new", live)]),
            &limits(),
        )
        .expect("secret child");
    assert_eq!(applied.stats.announcements_withheld, 1);
    assert!(
        !applied
            .events
            .iter()
            .any(|e| matches!(e, DerivedEvent::Announcement { .. }))
    );
}
