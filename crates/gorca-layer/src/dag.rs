// SPDX-License-Identifier: GPL-3.0-or-later
//! L0–L7 layer DAG topology validation (ADR-0039 LC-1, §3.1).
//!
//! The allowed dependency table is explicit: a layer may consume only from the lower layers
//! the ADR allows (L5 feedback is a separate envelope derived by the core, not a layer edge).
//! Validation rejects duplicate ids, missing endpoints/layers, self edges, cycles and any
//! reverse or forbidden edge (for example L3 content feeding L4 field).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::bounds::MAX_LAYERS;
use crate::error::LayerError;
use crate::layer::{LayerDescriptor, LayerId, LayerKind};

/// One dependency edge: `consumer` consumes from `producer`.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerEdge {
    pub consumer: LayerId,
    pub producer: LayerId,
}

/// A DAG validation violation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DagViolation {
    Empty,
    TooManyLayers,
    DuplicateLayer(LayerId),
    MissingLayer {
        edge: LayerEdge,
        missing: LayerId,
    },
    SelfEdge(LayerId),
    Cycle(Vec<LayerId>),
    UpwardEdge {
        producer: LayerKind,
        consumer: LayerKind,
    },
    MissingRequiredLayer(LayerKind),
}

/// Whether `producer` may feed `consumer` in the ADR-0039 L0–L7 DAG.
#[must_use]
pub const fn allowed_dependency(producer: LayerKind, consumer: LayerKind) -> bool {
    match producer {
        LayerKind::Source => matches!(consumer, LayerKind::Ingestion),
        LayerKind::Ingestion => matches!(consumer, LayerKind::Snapshot),
        LayerKind::Snapshot => matches!(
            consumer,
            LayerKind::Content
                | LayerKind::Field
                | LayerKind::Experience
                | LayerKind::Map
                | LayerKind::Presentation
        ),
        LayerKind::Content => matches!(consumer, LayerKind::Map | LayerKind::Presentation),
        LayerKind::Field => matches!(consumer, LayerKind::Presentation | LayerKind::Output),
        LayerKind::Experience => matches!(consumer, LayerKind::Map | LayerKind::Presentation),
        LayerKind::Map => matches!(consumer, LayerKind::Presentation),
        LayerKind::Presentation => matches!(consumer, LayerKind::Output),
        LayerKind::Output => false,
    }
}

/// Validated layer DAG; nodes and edges are stored in deterministic (`BTree`) order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LayerDag {
    nodes: BTreeMap<LayerId, LayerKind>,
    edges: BTreeSet<LayerEdge>,
}

impl LayerDag {
    /// Build and validate the DAG from descriptors and edges (the topological subset of the
    /// ADR-0039 DAG).
    ///
    /// # Errors
    /// Returns [`LayerError::Dag`] for any duplicate/missing layer, self edge, cycle or
    /// disallowed dependency, or a descriptor validation error.
    pub fn build(descriptors: &[LayerDescriptor], edges: &[LayerEdge]) -> Result<Self, LayerError> {
        if descriptors.is_empty() {
            return Err(LayerError::Dag(DagViolation::Empty));
        }
        if descriptors.len() > MAX_LAYERS {
            return Err(LayerError::Dag(DagViolation::TooManyLayers));
        }
        let mut nodes = BTreeMap::new();
        for descriptor in descriptors {
            descriptor.validate()?;
            if nodes
                .insert(descriptor.id.clone(), descriptor.kind)
                .is_some()
            {
                return Err(LayerError::Dag(DagViolation::DuplicateLayer(
                    descriptor.id.clone(),
                )));
            }
        }
        let mut edge_set = BTreeSet::new();
        for edge in edges {
            if edge.consumer == edge.producer {
                return Err(LayerError::Dag(DagViolation::SelfEdge(
                    edge.producer.clone(),
                )));
            }
            if let Some(missing) = [&edge.producer, &edge.consumer]
                .into_iter()
                .find(|id| !nodes.contains_key(*id))
            {
                return Err(LayerError::Dag(DagViolation::MissingLayer {
                    edge: edge.clone(),
                    missing: missing.clone(),
                }));
            }
            edge_set.insert(edge.clone());
        }
        if let Some(cycle) = find_cycle(&nodes, &edge_set) {
            return Err(LayerError::Dag(DagViolation::Cycle(cycle)));
        }
        for edge in &edge_set {
            let producer = nodes
                .get(&edge.producer)
                .copied()
                .unwrap_or(LayerKind::Source);
            let consumer = nodes
                .get(&edge.consumer)
                .copied()
                .unwrap_or(LayerKind::Output);
            if !allowed_dependency(producer, consumer) {
                return Err(LayerError::Dag(DagViolation::UpwardEdge {
                    producer,
                    consumer,
                }));
            }
        }
        Ok(Self {
            nodes,
            edges: edge_set,
        })
    }

    /// Build and additionally require that every kind in `required` is present.
    ///
    /// # Errors
    /// Returns [`LayerError::Dag`] with [`DagViolation::MissingRequiredLayer`] for the first
    /// missing required kind, or a [`LayerDag::build`] error.
    pub fn build_required(
        descriptors: &[LayerDescriptor],
        edges: &[LayerEdge],
        required: &[LayerKind],
    ) -> Result<Self, LayerError> {
        let dag = Self::build(descriptors, edges)?;
        for kind in required {
            if !dag.nodes.values().any(|k| k == kind) {
                return Err(LayerError::Dag(DagViolation::MissingRequiredLayer(*kind)));
            }
        }
        Ok(dag)
    }

    /// Deterministic topological order (producer before consumer; ties by DAG rank then id).
    #[must_use]
    pub fn topological_order(&self) -> Vec<LayerId> {
        let mut indegree: BTreeMap<&LayerId, usize> =
            self.nodes.keys().map(|id| (id, 0usize)).collect();
        let mut adj: BTreeMap<&LayerId, BTreeSet<&LayerId>> =
            self.nodes.keys().map(|id| (id, BTreeSet::new())).collect();
        for edge in &self.edges {
            if let Some(list) = adj.get_mut(&edge.producer)
                && list.insert(&edge.consumer)
                && let Some(deg) = indegree.get_mut(&edge.consumer)
            {
                *deg += 1;
            }
        }
        let mut ready: BTreeSet<(u8, &LayerId)> = indegree
            .iter()
            .filter(|(_, deg)| **deg == 0)
            .map(|(id, _)| {
                let rank = self.nodes.get(*id).map_or(u8::MAX, |k| k.rank());
                (rank, *id)
            })
            .collect();
        let mut out = Vec::with_capacity(self.nodes.len());
        while let Some((_, id)) = ready.pop_first() {
            out.push(id.clone());
            if let Some(nexts) = adj.get(id) {
                for next in nexts {
                    if let Some(deg) = indegree.get_mut(next) {
                        *deg = deg.saturating_sub(1);
                        if *deg == 0 {
                            let rank = self.nodes.get(*next).map_or(u8::MAX, |k| k.rank());
                            ready.insert((rank, *next));
                        }
                    }
                }
            }
        }
        out
    }

    /// Kind of one node.
    #[must_use]
    pub fn kind_of(&self, id: &LayerId) -> Option<LayerKind> {
        self.nodes.get(id).copied()
    }

    /// The validated edges.
    #[must_use]
    pub fn edges(&self) -> &BTreeSet<LayerEdge> {
        &self.edges
    }

    /// Number of nodes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// True when no node is present (never true for a built DAG).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

fn find_cycle(
    nodes: &BTreeMap<LayerId, LayerKind>,
    edges: &BTreeSet<LayerEdge>,
) -> Option<Vec<LayerId>> {
    let mut adj: BTreeMap<&LayerId, Vec<&LayerId>> =
        nodes.keys().map(|id| (id, Vec::new())).collect();
    for edge in edges {
        if let Some(list) = adj.get_mut(&edge.producer) {
            list.push(&edge.consumer);
        }
    }
    for list in adj.values_mut() {
        list.sort();
    }
    let mut state: BTreeMap<&LayerId, u8> = BTreeMap::new();
    let mut stack: Vec<&LayerId> = Vec::new();
    let mut cycle = Vec::new();
    for id in nodes.keys() {
        if state.get(id).copied().unwrap_or(0) == 0
            && dfs_cycle(id, &adj, &mut state, &mut stack, &mut cycle)
        {
            return Some(cycle);
        }
    }
    None
}

fn dfs_cycle<'a>(
    node: &'a LayerId,
    adj: &BTreeMap<&'a LayerId, Vec<&'a LayerId>>,
    state: &mut BTreeMap<&'a LayerId, u8>,
    stack: &mut Vec<&'a LayerId>,
    cycle: &mut Vec<LayerId>,
) -> bool {
    state.insert(node, 1);
    stack.push(node);
    if let Some(nexts) = adj.get(node) {
        for next in nexts {
            let next_state = state.get(*next).copied().unwrap_or(0);
            if next_state == 1 {
                let start = stack.iter().position(|id| *id == *next).unwrap_or(0);
                cycle.extend(stack[start..].iter().map(|id| (*id).clone()));
                cycle.push((*next).clone());
                return true;
            }
            if next_state == 0 && dfs_cycle(next, adj, state, stack, cycle) {
                return true;
            }
        }
    }
    stack.pop();
    state.insert(node, 2);
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layer::{Capabilities, LayerBudgets};
    use crate::privacy::PrivacyClass;
    use crate::version::{
        CONTENT_V1, EXP_V1, FACT_V1, FIELD_V1, GRAPH_V1, MAP_V1, OUTPUT_V1, PRES_V1,
    };

    fn lid(id: &'static str) -> LayerId {
        LayerId::new(id).unwrap()
    }

    fn desc(id: &'static str, kind: LayerKind) -> LayerDescriptor {
        let contract = match kind {
            LayerKind::Source | LayerKind::Ingestion => FACT_V1,
            LayerKind::Snapshot => GRAPH_V1,
            LayerKind::Content => CONTENT_V1,
            LayerKind::Field => FIELD_V1,
            LayerKind::Experience => EXP_V1,
            LayerKind::Map => MAP_V1,
            LayerKind::Presentation => PRES_V1,
            LayerKind::Output => OUTPUT_V1,
        };
        LayerDescriptor {
            id: lid(id),
            kind,
            impl_version: (1, 0),
            contracts: vec![contract],
            capabilities: Capabilities::ALL,
            privacy: Some(PrivacyClass::Secret),
            replaceable: true,
            budgets: LayerBudgets::field(),
        }
    }

    fn edge(producer: &'static str, consumer: &'static str) -> LayerEdge {
        LayerEdge {
            consumer: lid(consumer),
            producer: lid(producer),
        }
    }

    fn full_chain() -> (Vec<LayerDescriptor>, Vec<LayerEdge>) {
        let descriptors = vec![
            desc("source.atspi", LayerKind::Source),
            desc("ingest.main", LayerKind::Ingestion),
            desc("snapshot.graph", LayerKind::Snapshot),
            desc("content.views", LayerKind::Content),
            desc("field.main", LayerKind::Field),
            desc("experience.heuristics", LayerKind::Experience),
            desc("map.content", LayerKind::Map),
            desc("presentation.chooser", LayerKind::Presentation),
            desc("output.speech", LayerKind::Output),
        ];
        let edges = vec![
            edge("source.atspi", "ingest.main"),
            edge("ingest.main", "snapshot.graph"),
            edge("snapshot.graph", "content.views"),
            edge("snapshot.graph", "field.main"),
            edge("snapshot.graph", "experience.heuristics"),
            edge("snapshot.graph", "map.content"),
            edge("snapshot.graph", "presentation.chooser"),
            edge("content.views", "map.content"),
            edge("content.views", "presentation.chooser"),
            edge("field.main", "presentation.chooser"),
            edge("field.main", "output.speech"),
            edge("experience.heuristics", "map.content"),
            edge("experience.heuristics", "presentation.chooser"),
            edge("map.content", "presentation.chooser"),
            edge("presentation.chooser", "output.speech"),
        ];
        (descriptors, edges)
    }

    #[test]
    fn standard_l0_l7_chain_validates_and_orders_deterministically() {
        let (descriptors, edges) = full_chain();
        let dag = LayerDag::build_required(&descriptors, &edges, &LayerKind::ALL).unwrap();
        assert_eq!(dag.len(), 9);
        assert_eq!(dag.edges().len(), edges.len());
        let order = dag.topological_order();
        assert_eq!(order.len(), 9);
        let position = |id: &LayerId| order.iter().position(|x| x == id).unwrap();
        for edge in dag.edges() {
            assert!(
                position(&edge.producer) < position(&edge.consumer),
                "{edge:?}"
            );
        }
        assert_eq!(order[0], lid("source.atspi"));
        assert_eq!(order[order.len() - 1], lid("output.speech"));

        let mut reversed = descriptors;
        reversed.reverse();
        let mut edges_rev = edges;
        edges_rev.reverse();
        let dag2 = LayerDag::build_required(&reversed, &edges_rev, &LayerKind::ALL).unwrap();
        assert_eq!(dag2.topological_order(), order);
        assert_eq!(dag, dag2);
    }

    #[test]
    fn empty_duplicate_and_too_many_layers_are_rejected() {
        assert!(matches!(
            LayerDag::build(&[], &[]),
            Err(LayerError::Dag(DagViolation::Empty))
        ));
        let a = desc("content.a", LayerKind::Content);
        assert!(matches!(
            LayerDag::build(&[a.clone(), a], &[]),
            Err(LayerError::Dag(DagViolation::DuplicateLayer(_)))
        ));
        let many: Vec<LayerDescriptor> = (0..=MAX_LAYERS)
            .map(|i| {
                let id = LayerId::owned(format!("content.l{i}")).unwrap();
                LayerDescriptor {
                    id,
                    ..desc("content.a", LayerKind::Content)
                }
            })
            .collect();
        assert!(matches!(
            LayerDag::build(&many, &[]),
            Err(LayerError::Dag(DagViolation::TooManyLayers))
        ));
    }

    #[test]
    fn missing_layers_and_missing_required_kinds_are_rejected() {
        let descriptors = vec![desc("source.atspi", LayerKind::Source)];
        let missing_consumer = edge("source.atspi", "missing");
        assert!(matches!(
            LayerDag::build(&descriptors, &[missing_consumer]),
            Err(LayerError::Dag(DagViolation::MissingLayer { .. }))
        ));
        let missing_producer = edge("missing", "source.atspi");
        assert!(matches!(
            LayerDag::build(&descriptors, &[missing_producer]),
            Err(LayerError::Dag(DagViolation::MissingLayer { .. }))
        ));
        let dag = LayerDag::build(&descriptors, &[]).unwrap();
        assert_eq!(dag.len(), 1);
        assert_eq!(dag.kind_of(&lid("source.atspi")), Some(LayerKind::Source));
        assert_eq!(dag.kind_of(&lid("nope")), None);
        assert!(matches!(
            LayerDag::build_required(
                &descriptors,
                &[],
                &[LayerKind::Source, LayerKind::Ingestion]
            ),
            Err(LayerError::Dag(DagViolation::MissingRequiredLayer(
                LayerKind::Ingestion
            )))
        ));
    }

    #[test]
    fn self_edges_and_cycles_are_rejected_cycle_before_direction() {
        let descriptors = vec![
            desc("content.a", LayerKind::Content),
            desc("content.b", LayerKind::Content),
        ];
        assert!(matches!(
            LayerDag::build(&descriptors, &[edge("content.a", "content.a")]),
            Err(LayerError::Dag(DagViolation::SelfEdge(_)))
        ));
        let cycle_edges = [
            edge("content.a", "content.b"),
            edge("content.b", "content.a"),
        ];
        let err = LayerDag::build(&descriptors, &cycle_edges).unwrap_err();
        match err {
            LayerError::Dag(DagViolation::Cycle(cycle)) => {
                assert!(cycle.len() >= 2, "{cycle:?}");
                assert_eq!(cycle.first(), cycle.last());
            }
            other => panic!("expected cycle, got {other:?}"),
        }
        let descriptors = vec![
            desc("source.a", LayerKind::Source),
            desc("ingest.a", LayerKind::Ingestion),
        ];
        let cycle_edges = [edge("source.a", "ingest.a"), edge("ingest.a", "source.a")];
        assert!(matches!(
            LayerDag::build(&descriptors, &cycle_edges),
            Err(LayerError::Dag(DagViolation::Cycle(_)))
        ));
    }

    #[test]
    fn upward_and_forbidden_edges_are_rejected() {
        let descriptors = vec![
            desc("content.a", LayerKind::Content),
            desc("field.a", LayerKind::Field),
            desc("presentation.a", LayerKind::Presentation),
        ];
        // L4 must not depend on L3 or L6.
        assert_eq!(
            LayerDag::build(&descriptors, &[edge("content.a", "field.a")]),
            Err(LayerError::Dag(DagViolation::UpwardEdge {
                producer: LayerKind::Content,
                consumer: LayerKind::Field,
            }))
        );
        assert_eq!(
            LayerDag::build(&descriptors, &[edge("presentation.a", "content.a")]),
            Err(LayerError::Dag(DagViolation::UpwardEdge {
                producer: LayerKind::Presentation,
                consumer: LayerKind::Content,
            }))
        );
        // L3 may feed L6 but L6 may not feed L3.
        let ok = LayerDag::build(
            &descriptors,
            &[
                edge("content.a", "presentation.a"),
                edge("field.a", "presentation.a"),
            ],
        )
        .unwrap();
        assert_eq!(ok.edges().len(), 2);
    }

    #[test]
    fn dependency_table_matches_the_adr_samples() {
        assert!(allowed_dependency(
            LayerKind::Content,
            LayerKind::Presentation
        ));
        assert!(allowed_dependency(LayerKind::Map, LayerKind::Presentation));
        assert!(allowed_dependency(
            LayerKind::Experience,
            LayerKind::Presentation
        ));
        assert!(allowed_dependency(LayerKind::Snapshot, LayerKind::Field));
        assert!(!allowed_dependency(LayerKind::Content, LayerKind::Field));
        assert!(!allowed_dependency(
            LayerKind::Experience,
            LayerKind::Content
        ));
        assert!(!allowed_dependency(
            LayerKind::Output,
            LayerKind::Presentation
        ));
        assert!(!allowed_dependency(LayerKind::Content, LayerKind::Content));
        let edge_json = serde_json::to_string(&edge("content.a", "presentation.a")).unwrap();
        let back: LayerEdge = serde_json::from_str(&edge_json).unwrap();
        assert_eq!(back, edge("content.a", "presentation.a"));
        assert!(
            serde_json::from_str::<LayerEdge>(
                r#"{"consumer":"presentation.a","producer":"content.a","extra":1}"#
            )
            .is_err()
        );
    }
}
