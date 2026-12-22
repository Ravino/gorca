// SPDX-License-Identifier: GPL-3.0-or-later
//! Diagnostic `explain` output structs (ADR-0036 §3.5, §4.4): structured read-only views of a
//! field snapshot and its configuration diagnostic. Never spoken as scores.

use gorca_graph::GraphScope;
use gorca_model::Epoch;

use crate::alternative::Alternative;
use crate::config::{ConfigDiag, select_configuration};
use crate::field::FieldSnapshot;
use crate::math::{CoverageStatus, STATUS_COUNT};
use crate::tables::{FieldParams, FieldParamsMeta, REQ_CLASS_COUNT, ReqClass};

/// Whole-scope diagnostic view of a field snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldExplain {
    pub schema: &'static str,
    pub scope: GraphScope,
    pub revision: u64,
    pub epoch: Epoch,
    pub truncated: bool,
    pub params: FieldParamsMeta,
    pub channels_mask: u8,
    pub availability: [u16; 3],
    pub context: [u16; 3],
    pub node_count: u32,
    pub edge_count: u32,
    pub counts_by_status: [u32; STATUS_COUNT],
    pub counts_by_class: [u32; REQ_CLASS_COUNT],
    pub configuration: ConfigDiag,
}

/// Diagnostic view of one node (no text, no hashes).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NodeExplain {
    pub index: u32,
    pub role: u16,
    pub depth: u8,
    pub redacted: bool,
    pub req: [u16; 3],
    pub phi: u16,
    pub status: CoverageStatus,
    pub class: ReqClass,
    pub alternative: Option<Alternative>,
}

/// Build the whole-scope diagnostic; `M*` is diagnostic only (never applies channel changes).
#[must_use]
pub fn explain(field: &FieldSnapshot, params: &FieldParams) -> FieldExplain {
    FieldExplain {
        schema: field.meta.schema,
        scope: field.meta.scope,
        revision: field.meta.revision,
        epoch: field.meta.epoch,
        truncated: field.meta.truncated,
        params: field.meta.params,
        channels_mask: field.meta.channels_mask,
        availability: field.meta.availability,
        context: field.meta.context,
        node_count: u32::try_from(field.nodes.len()).unwrap_or(u32::MAX),
        edge_count: u32::try_from(field.edge_targets.len()).unwrap_or(u32::MAX),
        counts_by_status: field.summary.counts_by_status,
        counts_by_class: field.summary.counts_by_class,
        configuration: select_configuration(field, params),
    }
}

/// Build the diagnostic of one node; `None` when `index` is out of range.
#[must_use]
pub fn explain_node(field: &FieldSnapshot, index: u32) -> Option<NodeExplain> {
    let node = field.node(index)?;
    let identity = field.identities.get(usize::try_from(index).ok()?)?;
    Some(NodeExplain {
        index,
        role: identity.role,
        depth: identity.depth,
        redacted: identity.redacted,
        req: node.req,
        phi: node.phi,
        status: node.status_enum()?,
        class: node.class_enum()?,
        alternative: field.alternative(index),
    })
}
