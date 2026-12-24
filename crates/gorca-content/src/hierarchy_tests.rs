// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic hierarchy/Louvain tests.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::error::ContentError;
use crate::hierarchy::*;

fn edge(a: u32, b: u32, weight: u32) -> WeightedEdge {
    WeightedEdge { a, b, weight }
}

#[test]
fn louvain_empty_and_no_edges_are_deterministic() {
    let empty = louvain_communities(0, &[], HierarchyParams::v1()).expect("empty");
    assert!(empty.is_empty());
    assert!(!empty.fallback);
    let none = louvain_communities(3, &[], HierarchyParams::v1()).expect("no edges");
    assert!(none.fallback);
    assert_eq!(none.assignment, vec![0, 1, 2]);
    assert_eq!(none.len(), 3);
    assert_eq!(none.members(1).expect("members"), &[1]);
}

#[test]
fn louvain_two_cliques_ignores_edge_order_and_duplicates() {
    let mut edges = vec![
        edge(0, 1, 100),
        edge(1, 2, 100),
        edge(0, 2, 100),
        edge(3, 4, 100),
        edge(4, 5, 100),
        edge(3, 5, 100),
        edge(2, 3, 1),
    ];
    let params = HierarchyParams::v1();
    let first = louvain_communities(6, &edges, params).expect("first");
    edges.reverse();
    edges.push(edge(1, 0, 50));
    let second = louvain_communities(6, &edges, params).expect("second");
    assert_eq!(first.assignment, second.assignment, "edge order/duplicates");
    let members = |c: &Communities| {
        c.communities
            .iter()
            .map(|x| x.members.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(members(&first), members(&second));
    assert_eq!(first.version, HIERARCHY_VERSION);
    assert_eq!(first.len(), 2);
    assert_eq!(first.assignment[0], first.assignment[1]);
    assert_eq!(first.assignment[1], first.assignment[2]);
    assert_eq!(first.assignment[3], first.assignment[4]);
    assert_eq!(first.assignment[4], first.assignment[5]);
    assert_ne!(first.assignment[0], first.assignment[3]);
    assert!(!first.fallback);
    assert_eq!(first.members(0).expect("c0"), &[0, 1, 2]);
    assert_eq!(first.members(1).expect("c1"), &[3, 4, 5]);
    assert!(first.communities[0].internal_weight >= 300);
    // Repeated calls are bit-identical.
    let again = louvain_communities(6, &edges, params).expect("again");
    assert_eq!(second, again);
}

#[test]
fn louvain_tie_breaks_to_lowest_community_and_current() {
    // Two triangles plus a bridge node 6 with equal weight to each triangle: the tie picks the
    // lower community id (the first triangle) deterministically.
    let edges = vec![
        edge(0, 1, 10),
        edge(1, 2, 10),
        edge(0, 2, 10),
        edge(3, 4, 10),
        edge(4, 5, 10),
        edge(3, 5, 10),
        edge(0, 6, 10),
        edge(3, 6, 10),
    ];
    let out = louvain_communities(7, &edges, HierarchyParams::v1()).expect("tie");
    assert_eq!(out.len(), 2);
    assert_eq!(out.community_of(0), out.community_of(6));
    assert_ne!(out.community_of(3), out.community_of(6));
    assert!(out.modularity_milli > 0);
}

#[test]
fn louvain_bounds_and_invalid_inputs_fail_closed() {
    let params = HierarchyParams::v1();
    assert_eq!(
        louvain_communities(MAX_HIERARCHY_NODES + 1, &[], params),
        Err(ContentError::InvalidHierarchy)
    );
    assert_eq!(
        louvain_communities(2, &[edge(0, 9, 1)], params),
        Err(ContentError::InvalidHierarchy)
    );
    let mut bad = params;
    bad.resolution_milli = 0;
    assert_eq!(
        louvain_communities(2, &[edge(0, 1, 1)], bad),
        Err(ContentError::InvalidHierarchy)
    );
    let many: Vec<WeightedEdge> = (0..=MAX_HIERARCHY_EDGES)
        .map(|i| edge(0, 1, u32::try_from(i % 5 + 1).unwrap()))
        .collect();
    assert_eq!(
        louvain_communities(2, &many, params),
        Err(ContentError::InvalidHierarchy)
    );
    let mut bounded = params;
    bounded.max_nodes = 4;
    assert_eq!(
        louvain_communities(5, &[], bounded),
        Err(ContentError::InvalidHierarchy)
    );
}

#[test]
fn structural_communities_groups_by_key_with_fallback_tail() {
    let keys = [Some(7), None, Some(3), Some(7), None];
    let out = structural_communities(5, &keys, HierarchyParams::v1()).expect("structural");
    assert!(out.fallback);
    // Smallest-member ordering: [0,3], then None [1,4], then key 3 [2].
    assert_eq!(out.members(0).expect("c0"), &[0, 3]);
    assert_eq!(out.members(1).expect("c1"), &[1, 4]);
    assert_eq!(out.members(2).expect("c2"), &[2]);
    assert_eq!(out.assignment, vec![0, 1, 2, 0, 1]);
    assert_eq!(
        structural_communities(2, &[Some(1)], HierarchyParams::v1()),
        Err(ContentError::InvalidHierarchy)
    );
}
