// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca-represent`: the pure deterministic presentation-field math of Block 0.6.0 (ADR-0036).
//!
//! No tokio, no transport, no connector or document types, no I/O, no floating point in the
//! field math. The crate depends only on `gorca-model` and `gorca-graph` and provides:
//!
//! * exact fixed-point units and the corrected fixed-denominator `phi` and `psi` (ADR-0036
//!   §3.1–3.3): per-mille `u16` inputs, `Frac16` `u16` outputs, round half up, integer math;
//! * versioned data-driven tables `req.v1`, `wt.v1`, `field.v1` and node classification with
//!   `Unknown != Absent` and redaction precedence (§3.4, §3.7);
//! * [`field::build_field`] over the existing [`gorca_graph::GraphSnapshot`] seams (GV-1..GV-5):
//!   node fields, edge weights/`psi`, forward and reverse CSR, precomputed nearest covered
//!   alternative (<= 2 hops), and [`field::FieldSummary`] chooser lists (§3.6, §5.2);
//! * exact small-set channel diagnostic [`config::select_configuration`] (A1 integer
//!   enumeration + A2 exact rational oracle, mean-normalised objective, diagnostic only) (§3.5);
//! * [`eval::evaluate_da`] for thesis `D(A)` and task metrics (evaluation only) (§3.10);
//! * deterministic byte-equal JSONL export `gorca.field.v1` (§4.4) and [`explain`] structs.

pub mod alternative;
mod bignat;
pub mod config;
pub mod eval;
pub mod explain;
pub mod export;
pub mod field;
pub mod math;
pub mod tables;
pub mod units;

pub use alternative::{Alternative, NO_ALTERNATIVE, edge_kind_from_ordinal};
pub use config::{
    ChannelBenefit, ConfigDiag, SubsetScore, SubsetScores, select_configuration,
    select_configuration_a2,
};
pub use eval::{
    DaResult, EvalConfig, EvalError, EvalMetric, MetricBoundary, MetricDeviation, TaskMetrics,
    evaluate_da,
};
pub use explain::{FieldExplain, NodeExplain, explain, explain_node};
pub use export::{to_jsonl, write_jsonl};
pub use field::{
    COVERAGE_CATEGORIES, ChooserCategory, CoverageCategory, FieldMeta, FieldSnapshot, FieldSummary,
    NodeField, NodeIdentity, build_field, build_field_with_cancel,
};
pub use math::{
    ClassifiedNode, CoverageStatus, STATUS_COUNT, classify, endpoint_coverage, phi, psi,
};
pub use tables::{
    FieldParams, FieldParamsMeta, MatchCondition, REQ_CLASS_COUNT, ReqClass, ReqRow,
    RequirementDecision, RequirementTable, WeightRow, WeightTable, struct_known,
};
pub use units::{
    Availability, CHANNEL_COUNT, Channel, ChannelMask, Context, DEFAULT_MAX_NODES,
    ENCODING_MAX_SCALARS, FIELD_SCHEMA, FIELD_VERSION, Frac16, MAX_ALT_HOPS, MAX_CHANNELS,
    MAX_SUBSETS, MILLI, Milli, ONE16, REQUIREMENT_TABLE_VERSION, RRF_K, RRF_WEIGHTS_MILLI, ReqVec,
    WEIGHT_TABLE_VERSION, active_mask, clamp_vector,
};

#[cfg(test)]
mod tests;
