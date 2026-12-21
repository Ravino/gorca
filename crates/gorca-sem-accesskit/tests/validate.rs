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
//! Validation V-1..V-12, limits, malformed input and golden fixtures (ADR-0014 section 4.3).

mod common;

use common::*;
use gorca_model::{LocalId, PropMask};
use gorca_sem_accesskit::{
    ApplyStats, Current, NodeId, NodeUpdate, RectF, STATE_FOCUSED, SessionDecision, SessionGuard,
    TextData, TreeId, TreeState, TreeUpdate, UpdateError, ValueData, check_frame_len, validate,
};

fn full_update(tree: u64, root: u64, nodes: Vec<NodeUpdate>) -> TreeUpdate {
    TreeUpdate::new(Some(tree_info(tree, root, true)), nodes)
}

fn node(id: u64, role: &str) -> NodeUpdate {
    NodeUpdate::new(NodeId(id), role)
}

#[test]
fn golden_window_fixture_validates_with_expected_identity_bounds_and_stats() {
    let u = fixture_update("window.json");
    assert_eq!(u.nodes.len(), 4);
    let mut state = TreeState::new();
    let applied = state.apply(&u, &limits()).expect("golden window");
    assert_eq!(applied.tree, TreeId(1));
    assert_eq!(applied.root, NodeId(1));
    assert_eq!(applied.focus, Some(NodeId(2)));
    assert_eq!(
        applied.stats,
        ApplyStats {
            nodes_added: 4,
            ..ApplyStats::default()
        }
    );
    assert_eq!(applied.nodes.len(), 4);
    // Scale 2.0: physical bounds 1600x1200 become 800x600 logical.
    let root = state.node(TreeId(1), NodeId(1)).expect("root");
    assert_eq!(
        root.bounds_rect(),
        Some(gorca_model::Rect {
            x: 0,
            y: 0,
            w: 800,
            h: 600
        })
    );
    // LocalIds start at 1 and follow update order; LocalId(0) is the synthetic app root.
    assert_eq!(root.local, LocalId(1));
    assert_ne!(root.local, gorca_sem_accesskit::APP_ROOT_LOCAL);
    let button = state.node(TreeId(1), NodeId(2)).expect("button");
    assert_eq!(button.local, LocalId(2));
    assert_eq!(button.accessible_id, Some("close-button"));
    let check = state.node(TreeId(1), NodeId(4)).expect("check");
    assert_eq!(check.props.placeholder.as_deref(), Some("Your name"));
    assert_eq!(
        check.props.name_from,
        Some(gorca_sem_accesskit::NameFromKind::Author)
    );
    // A second validate does not mutate and yields the same result.
    let again = validate(&state, &u, &limits()).expect("validate pure");
    assert_eq!(again.tree, TreeId(1));
}

#[test]
fn malformed_fixtures_are_rejected_total() {
    let mut state = TreeState::new();
    let lim = limits();
    assert!(matches!(
        state.apply(&fixture_update("malformed_cycle.json"), &lim),
        Err(UpdateError::Cycle(_))
    ));
    assert!(matches!(
        state.apply(&fixture_update("malformed_duplicate_child.json"), &lim),
        Err(UpdateError::DuplicateChild { .. })
    ));
    assert!(matches!(
        state.apply(&fixture_update("malformed_unknown_child.json"), &lim),
        Err(UpdateError::UnknownChild { .. })
    ));
    assert!(
        state.tree_ids().next().is_none(),
        "rejected frames mutate nothing"
    );
}

#[test]
fn v1_limits_frame_update_tree_depth_and_edges() {
    let mut lim = limits();
    lim.max_frame_bytes = 100;
    assert!(matches!(
        check_frame_len(101, &lim),
        Err(UpdateError::FrameTooLarge {
            bytes: 101,
            max: 100
        })
    ));
    assert!(check_frame_len(100, &lim).is_ok());

    lim.max_update_nodes = 1;
    let u = full_update(1, 1, vec![node(1, "window"), node(2, "button")]);
    assert!(matches!(
        validate(&TreeState::new(), &u, &lim),
        Err(UpdateError::TooManyNodes { count: 2, max: 1 })
    ));

    let mut lim = limits();
    lim.max_tree_nodes = 2;
    let u = full_update(1, 1, vec![node(1, "window"), node(2, "button")]);
    let mut s = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    // 2 reachable nodes is at the limit; 3 exceeds it.
    let u2 = full_update(1, 1, vec![root.clone(), node(2, "button")]);
    assert!(s.apply(&u2, &lim).is_ok());
    let mut extra = node(3, "button");
    extra.children = vec![];
    let s2 = TreeState::new();
    let mut root3 = node(1, "window");
    root3.children = vec![NodeId(2), NodeId(3)];
    let u3 = full_update(1, 1, vec![root3, node(2, "button"), extra]);
    assert!(matches!(
        validate(&s2, &u3, &lim),
        Err(UpdateError::TooManyTreeNodes { count: 3, max: 2 })
    ));
    let _ = u;

    let mut lim = limits();
    lim.max_depth = 2;
    let mut a = node(1, "window");
    a.children = vec![NodeId(2)];
    let mut b = node(2, "group");
    b.children = vec![NodeId(3)];
    let mut c = node(3, "group");
    c.children = vec![NodeId(4)];
    let d = node(4, "button");
    let u = full_update(1, 1, vec![a, b, c, d]);
    assert!(matches!(
        validate(&TreeState::new(), &u, &lim),
        Err(UpdateError::TooDeep { depth: 3, max: 2 })
    ));

    let mut lim = limits();
    lim.max_tree_nodes = 2;
    let mut root = node(1, "window");
    root.children = vec![NodeId(2), NodeId(3), NodeId(4)];
    let u = full_update(
        1,
        1,
        vec![
            root,
            node(2, "button"),
            node(3, "button"),
            node(4, "button"),
        ],
    );
    assert!(matches!(
        validate(&TreeState::new(), &u, &lim),
        Err(UpdateError::TooManyEdges { count: 3, max: 2 })
    ));
}

#[test]
fn v2_tree_metadata_and_window_validation() {
    let s = TreeState::new();
    let lim = limits();
    let no_tree = TreeUpdate::new(None, vec![node(1, "window")]);
    assert_eq!(
        validate(&s, &no_tree, &lim),
        Err(UpdateError::MissingTreeInfo)
    );
    let reserved = full_update(0, 1, vec![node(1, "window")]);
    assert_eq!(
        validate(&s, &reserved, &lim),
        Err(UpdateError::ReservedTreeId(0))
    );
    for bad in [f64::NAN, f64::INFINITY, 0.0, -1.0, 0.09, 16.1] {
        let mut ti = tree_info(1, 1, true);
        ti.scale = Some(bad);
        let u = TreeUpdate::new(Some(ti), vec![node(1, "window")]);
        assert!(
            matches!(validate(&s, &u, &lim), Err(UpdateError::InvalidScale(_))),
            "{bad}"
        );
    }
    let bad_windows = [
        gorca_sem_accesskit::WindowInfo {
            title: "x".into(),
            origin: (f64::NAN, 0.0),
            size: (1.0, 1.0),
            active: false,
        },
        gorca_sem_accesskit::WindowInfo {
            title: "x".into(),
            origin: (0.0, 0.0),
            size: (-1.0, 1.0),
            active: false,
        },
        gorca_sem_accesskit::WindowInfo {
            title: "x".into(),
            origin: (2.0e7, 0.0),
            size: (1.0, 1.0),
            active: false,
        },
    ];
    for w in bad_windows {
        let mut ti = tree_info(1, 1, true);
        ti.window = Some(w);
        let u = TreeUpdate::new(Some(ti), vec![node(1, "window")]);
        assert!(matches!(
            validate(&s, &u, &lim),
            Err(UpdateError::InvalidWindow(_))
        ));
    }
    // Repeated metadata may omit fields and keeps the previous ones.
    let mut st = TreeState::new();
    let mut ti = tree_info(1, 1, true);
    ti.app_name = Some("Demo".into());
    ti.toolkit = Some("gtk4".into());
    ti.scale = Some(2.0);
    let u = TreeUpdate::new(Some(ti), vec![node(1, "window")]);
    st.apply(&u, &lim).expect("first");
    let mut ti2 = tree_info(1, 1, false);
    ti2.app_name = None;
    let mut root = node(1, "window");
    root.label = Some("Renamed".into());
    let u2 = TreeUpdate::new(Some(ti2), vec![root]);
    st.apply(&u2, &lim).expect("repeat");
    let info = st.tree_info(TreeId(1)).expect("info");
    assert_eq!(info.app_name.as_deref(), Some("Demo"));
    assert_eq!(info.toolkit.as_deref(), Some("gtk4"));
    assert_eq!(info.scale, Some(2.0));
}

#[test]
fn v3_ids_children_parents_and_removals() {
    let lim = limits();
    let s = TreeState::new();
    // Duplicate id.
    let u = full_update(1, 1, vec![node(1, "window"), node(1, "button")]);
    assert_eq!(
        validate(&s, &u, &lim),
        Err(UpdateError::DuplicateNodeId(NodeId(1)))
    );
    // Self child.
    let mut a = node(1, "window");
    a.children = vec![NodeId(1)];
    let u = full_update(1, 1, vec![a]);
    assert_eq!(
        validate(&s, &u, &lim),
        Err(UpdateError::SelfChild(NodeId(1)))
    );
    // Multiple parents.
    let mut root = node(1, "window");
    root.children = vec![NodeId(2), NodeId(3)];
    let mut b = node(2, "group");
    b.children = vec![NodeId(4)];
    let mut c = node(3, "group");
    c.children = vec![NodeId(4)];
    let u = full_update(1, 1, vec![root.clone(), b, c, node(4, "button")]);
    assert!(matches!(
        validate(&s, &u, &lim),
        Err(UpdateError::MultipleParents {
            child: NodeId(4),
            ..
        })
    ));
    // Removed node also present in nodes.
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    let mut u = full_update(1, 1, vec![root.clone(), node(2, "button")]);
    u.removed = vec![NodeId(2)];
    assert_eq!(
        validate(&s, &u, &lim),
        Err(UpdateError::RemovedNodePresent(NodeId(2)))
    );
    // Removed node still referenced by a live parent.
    let mut root2 = node(1, "window");
    root2.children = vec![NodeId(2)];
    st.apply(&full_update(1, 1, vec![root2, node(2, "button")]), &lim)
        .expect("first");
    let mut root3 = node(1, "window");
    root3.children = vec![NodeId(2)];
    let mut inc = TreeUpdate::new(None, vec![root3]);
    inc.removed = vec![NodeId(2)];
    assert_eq!(
        validate(&st, &inc, &lim),
        Err(UpdateError::RemovedStillReferenced {
            parent: NodeId(1),
            child: NodeId(2)
        })
    );
    // Text runs are never nodes (N-3).
    let u = full_update(1, 1, vec![node(1, "window"), node(2, "text_run")]);
    assert!(matches!(
        validate(&s, &u, &lim),
        Err(UpdateError::TextRunNode(NodeId(2)))
    ));
}

#[test]
fn v4_v5_cycles_root_focus_and_implicit_removals() {
    let lim = limits();
    let s = TreeState::new();
    // Root has a parent.
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    let mut child = node(2, "group");
    child.children = vec![NodeId(1)];
    let u = full_update(1, 1, vec![root, child]);
    assert_eq!(
        validate(&s, &u, &lim),
        Err(UpdateError::RootHasParent(NodeId(1)))
    );
    // Root missing from the update (full update replaces the tree).
    let u = full_update(1, 9, vec![node(2, "button")]);
    assert_eq!(
        validate(&s, &u, &lim),
        Err(UpdateError::RootMissing(NodeId(9)))
    );
    // Focus must be a live node of the tree.
    let u = TreeUpdate {
        tree: Some(tree_info(1, 1, true)),
        nodes: vec![node(1, "window")],
        focus: Some(NodeId(9)),
        removed: vec![],
    };
    assert_eq!(
        validate(&s, &u, &lim),
        Err(UpdateError::FocusNotLive(NodeId(9)))
    );
    // Implicit removal: an unreachable node is tombstoned.
    let mut root = node(1, "window");
    root.children = vec![NodeId(2), NodeId(3)];
    let mut st = TreeState::new();
    let applied = st
        .apply(
            &full_update(1, 1, vec![root, node(2, "button"), node(3, "button")]),
            &lim,
        )
        .expect("first");
    assert_eq!(applied.nodes.len(), 3);
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    let inc = TreeUpdate::new(None, vec![root]);
    let applied = st.apply(&inc, &lim).expect("incremental");
    assert_eq!(applied.removed.len(), 1);
    assert_eq!(applied.removed[0].id, NodeId(3));
    assert_eq!(
        applied.removed[0].reason,
        gorca_sem_accesskit::RemoveReason::Unreachable
    );
    assert!(matches!(
        applied
            .events
            .iter()
            .find(|e| matches!(e, gorca_sem_accesskit::DerivedEvent::NodeRemoved { .. })),
        Some(gorca_sem_accesskit::DerivedEvent::NodeRemoved { node })
            if *node == LocalId(3)
    ));
    assert!(st.node(TreeId(1), NodeId(3)).is_none());
    // An unreachable disconnected cycle still rejects the frame.
    let mut root = node(1, "window");
    root.children = vec![];
    let mut a = node(2, "group");
    a.children = vec![NodeId(3)];
    let mut b = node(3, "group");
    b.children = vec![NodeId(2)];
    let u = full_update(1, 1, vec![root, a, b]);
    assert!(matches!(validate(&s, &u, &lim), Err(UpdateError::Cycle(_))));
}

#[test]
fn v6_geometry_bounds_and_logical_conversion() {
    let mut lim = limits();
    lim.max_text_lines = 4;
    let bad_rects = [
        RectF {
            x: f64::NAN,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        },
        RectF {
            x: 0.0,
            y: f64::INFINITY,
            w: 1.0,
            h: 1.0,
        },
        RectF {
            x: 0.0,
            y: 0.0,
            w: -1.0,
            h: 1.0,
        },
        RectF {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: -1.0,
        },
        RectF {
            x: 1.0e10,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        },
        RectF {
            x: 0.0,
            y: 0.0,
            w: 1.0e10,
            h: 1.0,
        },
    ];
    for (i, r) in bad_rects.iter().enumerate() {
        let mut n = node(1, "window");
        n.bounds = Some(*r);
        let u = full_update(1, 1, vec![n]);
        let mut st = TreeState::new();
        let applied = st
            .apply(&u, &lim)
            .expect("bad bounds are absent, not rejected");
        assert_eq!(applied.stats.bad_bounds, 1, "{i}");
        assert!(
            st.node(TreeId(1), NodeId(1))
                .expect("root")
                .bounds
                .is_none()
        );
    }
    let ok = RectF {
        x: 10.0,
        y: 20.0,
        w: 100.5,
        h: 50.0,
    };
    assert_eq!(
        ok.to_logical_rect(2.0),
        Some(gorca_model::Rect {
            x: 5,
            y: 10,
            w: 50,
            h: 25
        })
    );
    // Saturating conversion never panics.
    let huge = RectF {
        x: 1.0e30,
        y: -1.0e30,
        w: 1.0e30,
        h: 1.0e30,
    };
    let r = huge.to_logical_rect(1.0).expect("finite");
    assert_eq!(r.x, i32::MAX);
    assert_eq!(r.y, i32::MIN);
    assert_eq!(r.w, u32::MAX);
}

#[test]
fn v7_text_offsets_are_clamped_and_selections_normalised() {
    let mut lim = limits();
    lim.max_selections = 8;
    let mut n = node(1, "paragraph");
    n.text = Some(TextData {
        value: "a\u{1F600}bc".into(), // 4 scalars
        word_starts: Some(vec![0, 99]),
        caret: Some(50),
        selections: vec![5..9, 2..1, 1..3, 2..4, 0..1],
        lines: Some(vec![
            gorca_sem_accesskit::TextLine {
                range: 0..99,
                text: "a\u{1F600}bc".into(),
                bounds: Some(RectF {
                    x: 0.0,
                    y: 0.0,
                    w: 10.0,
                    h: 10.0,
                }),
            },
            gorca_sem_accesskit::TextLine {
                range: 3..1,
                text: "bad".into(),
                bounds: None,
            },
        ]),
    });
    let u = full_update(1, 1, vec![n]);
    let mut st = TreeState::new();
    let applied = st.apply(&u, &lim).expect("text clamps");
    assert!(applied.stats.clamped_offsets > 0);
    assert_eq!(applied.stats.malformed_selections, 2); // 2..1 and 2..4 overlapping 1..3
    assert_eq!(applied.stats.malformed_lines, 1);
    let view = st.node(TreeId(1), NodeId(1)).expect("node");
    let t = view.text.expect("text");
    assert_eq!(t.scalar_len(), 4);
    assert_eq!(t.caret, Some(4));
    assert_eq!(t.word_starts.as_deref(), Some(&[0, 4][..]));
    // 5..9 -> 4..4 is valid and sorted before 0..1? sorting puts 0..1 first; 1..3; 4..4.
    assert_eq!(t.selections, vec![0..1, 1..3, 4..4]);
    let lines = t.lines.as_ref().expect("lines");
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].range, 0..4);
    // Anchoring stays on the container and clamps to its scalar length.
    let anchor = view.anchor(99).expect("anchor");
    assert_eq!(anchor.container, view.local);
    assert_eq!(anchor.offset, 4);
}

#[test]
fn v8_roles_states_actions_strings_values_and_props() {
    let mut lim = limits();
    lim.max_label_bytes = 4;
    lim.max_role_bytes = 6;
    lim.max_action_bytes = 10;
    lim.max_accessible_id_bytes = 3;
    lim.max_actions_per_node = 3;
    lim.max_value_text_bytes = 5;
    let mut n = node(1, "window");
    n.label = Some("abcdef".into());
    n.description = Some("desc".into());
    n.states = STATE_FOCUSED | (1 << 60) | (1 << 61);
    n.actions = vec![
        "click".into(),
        "teleport".into(),
        "custom:jump".into(),
        "focus".into(),
    ];
    n.accessible_id = Some("identifier".into());
    n.value = Some(ValueData::Text("longvalue".into()));
    n.props.level = Some(999);
    n.props.pos_in_set = Some(0);
    n.props.row_span = Some(0);
    let u = full_update(1, 1, vec![n]);
    let mut st = TreeState::new();
    let applied = st.apply(&u, &lim).expect("capped");
    assert_eq!(applied.stats.unknown_state_bits, 2);
    assert_eq!(applied.stats.truncated_strings, 5); // label, accessible_id, value, 2 actions
    assert_eq!(applied.stats.truncated_actions, 1);
    assert_eq!(applied.stats.malformed_properties, 3);
    assert!(applied.stats.custom_actions >= 2);
    let view = st.node(TreeId(1), NodeId(1)).expect("node");
    assert_eq!(view.label, Some("abcd"));
    assert_eq!(view.accessible_id, Some("ide"));
    assert_eq!(applied.stats.unknown_actions, 2);
    assert_eq!(applied.stats.custom_actions, 2);
    assert_eq!(view.actions, &["click", "custom:tel", "custom:jum"]);
    assert_eq!(view.states & (1 << 60), 0);
    assert_eq!(view.props.level, Some(255));
    assert_eq!(view.props.pos_in_set, None);
    assert_eq!(view.props.row_span, Some(1));
    assert_eq!(view.value, Some(&ValueData::Text("longv".into())));
    // Unknown role, bad value and malformed props are counted/absent, never rejected.
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    let mut n = node(2, "not_a_real_role");
    n.value = Some(ValueData::Range {
        current: 1.0,
        min: f64::NAN,
        max: 2.0,
        step: Some(-1.0),
    });
    n.props.current = Some(Current::Page);
    let u = full_update(1, 1, vec![root, n]);
    let lim = limits();
    let mut st = TreeState::new();
    let applied = st.apply(&u, &lim).expect("unknown allowed");
    assert_eq!(applied.stats.unmapped_roles, 1);
    assert_eq!(applied.stats.bad_value, 1);
    assert_eq!(applied.stats.malformed_properties, 0);
    let view = st.node(TreeId(1), NodeId(2)).expect("unknown role node");
    assert_eq!(view.value, None);
    assert!(
        view.notes
            .contains(gorca_model::sem::Notes::UNMAPPED_ENGINE_ROLE)
    );
    // Invalid text_run role is rejected before role truncation can hide it.
    let u = full_update(1, 1, vec![node(1, "text_run")]);
    assert!(matches!(
        validate(&TreeState::new(), &u, &lim),
        Err(UpdateError::TextRunNode(_))
    ));
}

#[test]
fn v9_update_replaces_the_complete_record_and_clears_absent_fields() {
    let lim = limits();
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.label = Some("Old".into());
    root.description = Some("desc".into());
    root.bounds = Some(RectF {
        x: 0.0,
        y: 0.0,
        w: 10.0,
        h: 10.0,
    });
    root.accessible_id = Some("id1".into());
    root.actions = vec!["click".into()];
    root.text = Some(TextData {
        value: "abc".into(),
        caret: Some(1),
        ..TextData::default()
    });
    let mut child = node(2, "button");
    child.label = Some("Keep".into());
    root.children = vec![NodeId(2)];
    st.apply(&full_update(1, 1, vec![root, child]), &lim)
        .expect("first");
    let mut root = node(1, "window");
    root.children = vec![NodeId(2)];
    // label None, description None, bounds None, accessible_id None, actions empty, text None.
    let mut inc = TreeUpdate::new(None, vec![root]);
    inc.focus = None;
    let applied = st.apply(&inc, &lim).expect("replace");
    let view = st.node(TreeId(1), NodeId(1)).expect("root");
    assert_eq!(view.label, None);
    assert_eq!(view.description, None);
    assert_eq!(view.bounds, None);
    assert_eq!(view.accessible_id, None);
    assert!(view.actions.is_empty());
    assert_eq!(view.text, None);
    let ev = applied
        .events
        .iter()
        .find(|e| {
            matches!(
                e,
                gorca_sem_accesskit::DerivedEvent::PropertiesChanged { .. }
            )
        })
        .expect("properties event");
    match ev {
        gorca_sem_accesskit::DerivedEvent::PropertiesChanged { node, mask } => {
            assert_eq!(*node, view.local);
            assert!(mask.contains(PropMask::NAME));
            assert!(mask.contains(PropMask::DESCRIPTION));
            assert!(mask.contains(PropMask::BOUNDS));
            assert!(mask.contains(PropMask::ACCESSIBLE_ID));
            assert!(mask.contains(PropMask::ATTRS));
        }
        _ => unreachable!(),
    }
}

#[test]
fn v10_session_guard_closes_after_three_invalid_and_resyncs_on_full_or_new_tree() {
    let mut g = SessionGuard::new();
    let inc = TreeUpdate::new(None, vec![]);
    let mut full = full_update(1, 1, vec![node(1, "window")]);
    full.focus = Some(NodeId(1));
    assert_eq!(g.admit(&full), SessionDecision::Apply);
    assert_eq!(g.on_error(&full), SessionDecision::DropResync);
    assert!(g.needs_resync());
    assert_eq!(g.admit(&inc), SessionDecision::DropResync);
    let mut partial_same = TreeUpdate::new(Some(tree_info(1, 1, false)), vec![node(1, "window")]);
    partial_same.focus = Some(NodeId(1));
    assert_eq!(g.admit(&partial_same), SessionDecision::DropResync);
    assert_eq!(g.admit(&full), SessionDecision::Apply);
    g.on_success(&full);
    assert!(!g.needs_resync());
    assert_eq!(g.consecutive_invalid(), 0);
    // New TreeId resyncs too.
    g.on_error(&full);
    let mut new_tree = full_update(2, 1, vec![node(1, "window")]);
    new_tree.focus = Some(NodeId(1));
    assert_eq!(g.admit(&new_tree), SessionDecision::Apply);
    g.on_success(&new_tree);
    // Three consecutive invalid frames close the session.
    assert_eq!(g.on_error(&full), SessionDecision::DropResync);
    assert_eq!(g.on_error(&full), SessionDecision::DropResync);
    assert_eq!(g.on_error(&full), SessionDecision::Close);
    assert!(g.is_closed());
    assert_eq!(g.admit(&full), SessionDecision::Close);
    assert_eq!(g.protocol_errors(), 5);
    assert_eq!(g.updates_invalid(), 5);
}

#[test]
fn multi_tree_total_node_and_text_caps_are_enforced() {
    use gorca_sem_accesskit::STATE_MODAL;

    let mut lim = limits();
    lim.max_trees = 1;
    let mut st = TreeState::new();
    st.apply(&full_update(1, 1, vec![node(1, "window")]), &lim)
        .expect("tree 1");
    assert_eq!(
        validate(&st, &full_update(2, 1, vec![node(1, "window")]), &lim),
        Err(UpdateError::TooManyTrees { count: 2, max: 1 })
    );
    assert_eq!(st.tree_ids().collect::<Vec<_>>(), vec![TreeId(1)]);

    let mut lim = limits();
    lim.max_total_nodes = 3;
    let mut st = TreeState::new();
    let pair = |tree: u64| {
        let mut root = node(1, "window");
        root.children = vec![NodeId(2)];
        full_update(tree, 1, vec![root, node(2, "button")])
    };
    st.apply(&pair(1), &lim).expect("tree 1");
    assert_eq!(
        validate(&st, &pair(2), &lim),
        Err(UpdateError::TooManyTotalNodes { count: 4, max: 3 })
    );
    assert_eq!(st.node_count_total(), 2);

    let mut lim = limits();
    lim.max_total_text_bytes = 4;
    let mut n = node(1, "text_input");
    n.text = Some(TextData {
        value: "hello".into(),
        ..TextData::default()
    });
    let err = TreeState::new()
        .apply(&full_update(1, 1, vec![n]), &lim)
        .expect_err("text cap");
    assert!(
        matches!(err, UpdateError::TooManyTextBytes { bytes, max: 4 } if bytes >= 5),
        "{err:?}"
    );

    // The modal/password shape stays accepted under normal limits (control).
    let mut dialog = node(3, "dialog");
    dialog.states = STATE_MODAL;
    dialog.children = vec![NodeId(4)];
    let mut pw = node(4, "password_input");
    pw.label = Some("PW".into());
    let mut root = node(1, "window");
    root.children = vec![NodeId(3)];
    TreeState::new()
        .apply(&full_update(1, 1, vec![root, dialog, pw]), &limits())
        .expect("modal control");
}

#[test]
fn budgeted_apply_aborts_before_commit_and_keeps_previous_state() {
    use std::time::Duration;

    let lim = limits();
    let mut st = TreeState::new();
    let mut root = node(1, "window");
    root.label = Some("Original".into());
    root.children = vec![NodeId(2)];
    let mut button = node(2, "button");
    button.label = Some("Keep".into());
    st.apply(&full_update(1, 1, vec![root, button]), &lim)
        .expect("base");

    let mut root2 = node(1, "window");
    root2.label = Some("Changed".into());
    let update = TreeUpdate::new(None, vec![root2]);
    let err = st
        .apply_budgeted(&update, &lim, Duration::ZERO)
        .expect_err("zero budget must abort");
    assert_eq!(err, UpdateError::WorkBudgetExceeded);
    let view = st.node(TreeId(1), NodeId(1)).expect("root survives");
    assert_eq!(view.label, Some("Original"));
    assert_eq!(st.node_count(TreeId(1)), 2);

    // A non-zero budget still commits small incremental updates.
    let applied = st
        .apply_budgeted(&update, &lim, Duration::from_millis(50))
        .expect("incremental");
    assert_eq!(applied.stats.nodes_updated, 1);
    assert_eq!(
        st.node(TreeId(1), NodeId(1)).expect("root").label,
        Some("Changed")
    );
}
