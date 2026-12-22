// SPDX-License-Identifier: GPL-3.0-or-later
//! Golden, negative, property and determinism tests (ADR-0036 §3.11).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

use std::sync::Arc;
use std::time::Instant;

use gorca_graph::types::EdgeKind;
use gorca_graph::{
    AppStableId, GraphKeys, GraphLimits, GraphScope, GraphSnapshot, NodeFeatures, NodeInfo,
    NodeProvider, TOOLKIT_GTK, build_snapshot,
};
use gorca_model::{AppId, ConnectorId, DocId, Epoch, LocalId, NodeKey, SemRole};

use crate::alternative::{Alternative, NO_ALTERNATIVE, edge_kind_from_ordinal};
use crate::bignat::BigNat;
use crate::config::{ChannelBenefit, ConfigDiag, select_configuration, select_configuration_a2};
use crate::eval::{EvalConfig, EvalError, EvalMetric, MetricBoundary, TaskMetrics, evaluate_da};
use crate::explain::{explain, explain_node};
use crate::export::to_jsonl;
use crate::field::{
    COVERAGE_CATEGORIES, CoverageCategory, FieldMeta, FieldSnapshot, FieldSummary, NodeField,
    NodeIdentity, build_field,
};
use crate::math::{CoverageStatus, classify, endpoint_coverage, phi, printed_eq4, psi};
use crate::tables::{
    FieldParams, FieldParamsMeta, MatchCondition, REQ_CLASS_COUNT, ReqClass, RequirementDecision,
    RequirementTable, STRUCT_KNOWN_BIT, WeightTable, struct_known,
};
use crate::units::{
    Availability, CHANNEL_COUNT, Channel, ChannelMask, Context, FIELD_SCHEMA, Frac16, MAX_ALT_HOPS,
    MAX_SUBSETS, MILLI, Milli, ONE16, active_mask,
};

// --------------------------------------------------------------------------- helpers

fn flags_known() -> u16 {
    STRUCT_KNOWN_BIT
}

fn node(role: SemRole, name_len: u16, desc_len: u16, text_len: u32) -> NodeFeatures {
    NodeFeatures {
        role: role as u16,
        flags: flags_known(),
        name_len,
        desc_len,
        text_len,
        ..NodeFeatures::default()
    }
}

fn node_raw(
    role: u16,
    flags: u16,
    redacted: bool,
    name_len: u16,
    desc_len: u16,
    text_len: u32,
) -> NodeFeatures {
    NodeFeatures {
        role,
        flags,
        redacted,
        name_len,
        desc_len,
        text_len,
        ..NodeFeatures::default()
    }
}

fn snapshot(nodes: Vec<NodeFeatures>, edges: &[(u32, u32, EdgeKind)]) -> GraphSnapshot {
    let mut sorted: Vec<(u32, u32, EdgeKind)> = edges.to_vec();
    sorted.sort_by_key(|(from, to, kind)| (*from, *to, kind.ordinal()));
    let n = nodes.len();
    let mut offsets: Vec<u32> = Vec::with_capacity(n + 1);
    let mut targets = Vec::new();
    let mut kinds = Vec::new();
    let mut cursor = 0usize;
    for i in 0..n {
        offsets.push(targets.len() as u32);
        while cursor < sorted.len() && sorted[cursor].0 as usize == i {
            targets.push(sorted[cursor].1);
            kinds.push(sorted[cursor].2);
            cursor += 1;
        }
    }
    offsets.push(targets.len() as u32);
    GraphSnapshot {
        scope: GraphScope::Desktop,
        built_at: Instant::now(),
        epoch: Epoch(1),
        revision: 1,
        nodes: nodes.into(),
        edge_offsets: offsets.into(),
        edge_targets: targets.into(),
        edge_kinds: kinds.into(),
        truncated: false,
    }
}

fn avail(speech: u16, braille: u16, layout: u16) -> [Milli; 3] {
    [Milli(speech), Milli(braille), Milli(layout)]
}

fn ctx_one() -> [Milli; 3] {
    [Milli::ONE; 3]
}

fn synthetic_field(
    reqs: &[[u16; 3]],
    availability: [u16; 3],
    context: [u16; 3],
    theta: u16,
    lambda_milli: u16,
) -> FieldSnapshot {
    let av = availability.map(Milli::from_per_mille);
    let cx = context.map(Milli::from_per_mille);
    let m_cur = active_mask(&av);
    let theta_q = Frac16(theta);
    let mut nodes = Vec::new();
    let mut identities = Vec::new();
    let mut counts_by_status = [0u32; 6];
    let mut counts_by_class = [0u32; REQ_CLASS_COUNT];
    let mut covered = Vec::new();
    let mut partial = Vec::new();
    let mut uncovered = Vec::new();
    let mut unknown = Vec::new();
    for (i, raw_req) in reqs.iter().enumerate() {
        let r = raw_req.map(Milli::from_per_mille);
        let r_sum: u16 = r
            .iter()
            .map(|v| v.clamped_value())
            .fold(0u16, u16::saturating_add);
        let (status, class, coverage) = if r_sum == 0 {
            (
                CoverageStatus::ExcludedStructural,
                ReqClass::None,
                Frac16::ZERO,
            )
        } else {
            let coverage = phi(&r, &av, &cx, m_cur);
            let status = if coverage.0 >= theta_q.0 {
                CoverageStatus::Covered
            } else if coverage.0 > 0 {
                CoverageStatus::Partial
            } else {
                CoverageStatus::Uncovered
            };
            (status, ReqClass::TextContent, coverage)
        };
        counts_by_status[usize::from(status.code())] += 1;
        counts_by_class[usize::from(class.code())] += 1;
        let idx = i as u32;
        match status {
            CoverageStatus::Covered => covered.push(idx),
            CoverageStatus::Partial => partial.push(idx),
            CoverageStatus::Uncovered => uncovered.push(idx),
            CoverageStatus::Unknown => unknown.push(idx),
            _ => {}
        }
        nodes.push(NodeField {
            req: r.map(Milli::clamped_value),
            phi: coverage.0,
            alt_target: NO_ALTERNATIVE,
            status: status.code(),
            class: class.code(),
            alt_hops: 0,
            alt_kind: 0,
        });
        identities.push(NodeIdentity {
            role: SemRole::Paragraph as u16,
            depth: 0,
            redacted: false,
        });
    }
    let params = FieldParams {
        theta: theta_q,
        lambda: Milli(lambda_milli),
        ..FieldParams::v1()
    };
    let empty_u32: Arc<[u32]> = Arc::from(Vec::<u32>::new());
    let empty_u16: Arc<[u16]> = Arc::from(Vec::<u16>::new());
    FieldSnapshot {
        meta: FieldMeta {
            schema: FIELD_SCHEMA,
            scope: GraphScope::Desktop,
            revision: 1,
            epoch: Epoch(1),
            truncated: false,
            params: FieldParamsMeta::new(&params),
            channels_mask: m_cur.bits(),
            availability: av.map(Milli::clamped_value),
            context: cx.map(Milli::clamped_value),
        },
        nodes: nodes.into(),
        identities: identities.into(),
        edge_offsets: Arc::from(vec![0u32]),
        edge_targets: empty_u32.clone(),
        edge_kinds: Arc::from(Vec::<EdgeKind>::new()),
        edge_weight: empty_u16.clone(),
        edge_psi: empty_u16.clone(),
        rev_offsets: Arc::from(vec![0u32]),
        rev_sources: empty_u32.clone(),
        rev_edge: empty_u32,
        summary: FieldSummary {
            counts_by_status,
            counts_by_class,
            uncovered: uncovered.into(),
            partial: partial.into(),
            unknown: unknown.into(),
            covered: covered.into(),
        },
    }
}

/// Deterministic LCG for seeded property tests (no external dependency).
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1))
    }

    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

// --------------------------------------------------------------------------- phi

#[test]
fn phi_worked_examples_and_constants() {
    // ADR-0036 §3.2 golden table (gorca channel order: speech, braille, layout).
    let r = [Milli(300), Milli(700), Milli(1000)];
    let all_k = [Milli::ONE; 3];
    let all = ChannelMask::ALL;
    assert_eq!(phi(&r, &avail(1000, 1000, 1000), &all_k, all).0, 65535);
    assert_eq!(phi(&r, &avail(1000, 1000, 500), &all_k, all).0, 49151);
    assert_eq!(phi(&r, &avail(1000, 1000, 0), &all_k, all).0, 32768);
    assert_eq!(
        phi(
            &r,
            &avail(1000, 1000, 0),
            &all_k,
            ChannelMask::single(Channel::Speech)
        )
        .0,
        9830
    );
    assert_eq!(
        phi(
            &r,
            &avail(1000, 1000, 0),
            &all_k,
            ChannelMask::single(Channel::Braille)
        )
        .0,
        22937
    );
    let sp_br = ChannelMask::single(Channel::Speech).with(Channel::Braille);
    assert_eq!(phi(&r, &avail(1000, 1000, 0), &all_k, sp_br).0, 32768);
    let formula = [Milli(500), Milli(300), Milli(900)];
    assert_eq!(phi(&formula, &avail(1000, 1000, 0), &all_k, all).0, 30840);
    // Constants 0.5, 0.75, 0.9.
    assert_eq!(
        phi(
            &[Milli(1), Milli(1), Milli(0)],
            &avail(1000, 1000, 1000),
            &all_k,
            ChannelMask::single(Channel::Speech)
        )
        .0,
        32768
    );
    assert_eq!(
        phi(
            &[Milli(3), Milli(1), Milli(0)],
            &avail(1000, 1000, 1000),
            &all_k,
            ChannelMask::single(Channel::Speech)
        )
        .0,
        49151
    );
    assert_eq!(
        phi(
            &[Milli(9), Milli(1), Milli(0)],
            &avail(1000, 1000, 1000),
            &all_k,
            ChannelMask::single(Channel::Speech)
        )
        .0,
        58982
    );
    // Zero requirement: no division by zero.
    assert_eq!(
        phi(&[Milli::ZERO; 3], &avail(1000, 1000, 1000), &all_k, all).0,
        0
    );
    // Empty mask with R > 0 gives 0.
    assert_eq!(
        phi(&r, &avail(1000, 1000, 0), &all_k, ChannelMask::EMPTY).0,
        0
    );
}

#[test]
fn phi_rejects_printed_eq4_and_freezes_nonmonotonicity() {
    let r = [Milli(300), Milli(700), Milli(1000)];
    let u = avail(1000, 1000, 0);
    let k = [Milli::ONE; 3];
    let all = ChannelMask::ALL;
    let sp = ChannelMask::single(Channel::Speech);
    let br = ChannelMask::single(Channel::Braille);
    let sp_br = sp.with(Channel::Braille);
    // Printed Eq. (4): 1.0 for every proper subset, 0.5 for all (the defect).
    assert_eq!(printed_eq4(&r, &u, &k, sp).0, 65535);
    assert_eq!(printed_eq4(&r, &u, &k, br).0, 65535);
    assert_eq!(printed_eq4(&r, &u, &k, sp_br).0, 65535);
    assert_eq!(printed_eq4(&r, &u, &k, all).0, 32768);
    // Fixed denominator: 0.15 / 0.35 / 0.5 / 0.5.
    assert_eq!(phi(&r, &u, &k, sp).0, 9830);
    assert_eq!(phi(&r, &u, &k, br).0, 22937);
    assert_eq!(phi(&r, &u, &k, sp_br).0, 32768);
    assert_eq!(phi(&r, &u, &k, all).0, 32768);
    // Non-monotonicity of the printed formula: {Layout} 1.0 > {Layout, Speech} 0.5.
    let r2 = [Milli(1000), Milli(0), Milli(1000)];
    let k2 = [Milli(0), Milli(1000), Milli(1000)];
    let u2 = [Milli::ONE; 3];
    let layout = ChannelMask::single(Channel::Layout);
    let layout_speech = layout.with(Channel::Speech);
    assert_eq!(printed_eq4(&r2, &u2, &k2, layout).0, 65535);
    assert_eq!(printed_eq4(&r2, &u2, &k2, layout_speech).0, 32768);
    assert!(printed_eq4(&r2, &u2, &k2, layout) > printed_eq4(&r2, &u2, &k2, layout_speech));
    // Fixed denominator is monotone and equal on both.
    assert_eq!(phi(&r2, &u2, &k2, layout).0, 32768);
    assert_eq!(phi(&r2, &u2, &k2, layout_speech).0, 32768);
}

#[test]
fn phi_property_bounds_monotonicity_and_endpoints() {
    let vals = [0u16, 100, 1000];
    for &r0 in &vals {
        for &r1 in &vals {
            for &r2 in &vals {
                let r = [Milli(r0), Milli(r1), Milli(r2)];
                let required_total = r0 + r1 + r2;
                for &u0 in &vals {
                    for &u1 in &vals {
                        for &u2 in &vals {
                            let u = [Milli(u0), Milli(u1), Milli(u2)];
                            for &k0 in &vals {
                                for &k1 in &vals {
                                    for &k2 in &vals {
                                        let k = [Milli(k0), Milli(k1), Milli(k2)];
                                        let mut values = [0u16; 8];
                                        for mask_bits in 0u8..=7 {
                                            let mask = ChannelMask::from_bits(mask_bits);
                                            let got = phi(&r, &u, &k, mask).0;
                                            values[usize::from(mask_bits)] = got;
                                            // Monotone in M: adding a channel never decreases phi;
                                            // removing one channel never increases phi.
                                            if mask_bits > 0 {
                                                let mut max_ok = 0u16;
                                                for bit in 0..3 {
                                                    if mask_bits & (1 << bit) != 0 {
                                                        let sub = mask_bits & !(1 << bit);
                                                        max_ok =
                                                            max_ok.max(values[usize::from(sub)]);
                                                    }
                                                }
                                                assert!(got >= max_ok);
                                            }
                                            // phi == 1 iff every required channel is selected and fully available.
                                            let full = required_total > 0
                                                && (0..3).all(|i| {
                                                    let req = [r0, r1, r2][i];
                                                    if req == 0 {
                                                        true
                                                    } else {
                                                        mask.contains(Channel::ALL[i])
                                                            && [u0, u1, u2][i] == 1000
                                                            && [k0, k1, k2][i] == 1000
                                                    }
                                                });
                                            if full {
                                                assert_eq!(got, ONE16, "full coverage expected");
                                            } else if required_total > 0 {
                                                assert!(
                                                    got < ONE16,
                                                    "partial coverage must be < 1"
                                                );
                                            }
                                            // phi == 0 iff no selected required channel contributes.
                                            let contributes = (0..3).any(|i| {
                                                [r0, r1, r2][i] > 0
                                                    && mask.contains(Channel::ALL[i])
                                                    && [u0, u1, u2][i] > 0
                                                    && [k0, k1, k2][i] > 0
                                            });
                                            assert_eq!(got == 0, !contributes);
                                        }
                                        // Monotone in u and k: raising a component to 1000 never lowers phi.
                                        for mask_bits in 0u8..=7 {
                                            let mask = ChannelMask::from_bits(mask_bits);
                                            let base = phi(&r, &u, &k, mask).0;
                                            for i in 0..3 {
                                                let mut u2 = u;
                                                u2[i] = Milli(1000);
                                                assert!(phi(&r, &u2, &k, mask).0 >= base);
                                                let mut k_hi = k;
                                                k_hi[i] = Milli(1000);
                                                assert!(phi(&r, &u, &k_hi, mask).0 >= base);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn phi_p4_no_overflow_and_limits() {
    let max = [Milli(1000); 3];
    assert_eq!(phi(&max, &max, &max, ChannelMask::ALL).0, 65535);
    // Hostile inputs clamp to per-mille 1000.
    let hostile = [Milli(u16::MAX); 3];
    assert_eq!(phi(&hostile, &hostile, &hostile, ChannelMask::ALL).0, 65535);
    assert_eq!(phi(&max, &max, &max, ChannelMask::from_bits(0xff)).0, 65535);
    // Boundary arithmetic: max numerator 3*1000^3, max denominator 1000^2*3000.
    let q = phi(&max, &max, &max, ChannelMask::ALL).0;
    assert_eq!(q, 65535);
    // The smallest positive ratio rounds down to 0 by exact integer rounding.
    assert_eq!(
        phi(
            &[Milli(1), Milli(0), Milli(0)],
            &avail(1, 0, 0),
            &[Milli(1); 3],
            ChannelMask::single(Channel::Speech)
        )
        .0,
        0
    );
    // Exact integer agreement at a non-trivial point.
    let r = [Milli(123), Milli(456), Milli(789)];
    let u = [Milli(321), Milli(654), Milli(987)];
    let k = [Milli(111), Milli(222), Milli(333)];
    let numer: u128 = 123u128 * 321 * 111 + 456u128 * 654 * 222 + 789u128 * 987 * 333;
    let den: u128 = 1000u128 * 1000 * (123 + 456 + 789);
    let expected = ((2 * numer * u128::from(ONE16) + den) / (2 * den)) as u16;
    assert_eq!(phi(&r, &u, &k, ChannelMask::ALL).0, expected);
}

#[test]
fn psi_properties_bounds_and_rounding() {
    let cs = [0u16, 1, 30840, 32768, 65535];
    let ws = [0u16, 1, 500, 900, 1000];
    for &ci in &cs {
        for &cj in &cs {
            let mut prev = 0u16;
            for &w in &ws {
                let got = psi(Frac16(ci), Frac16(cj), Milli(w)).0;
                let min_c = ci.min(cj);
                assert!(got <= min_c);
                // Exact round-half-up: 0 iff min_c*w < 500 (includes w=0 and min_c=0).
                let exact = u128::from(min_c) * u128::from(w);
                assert_eq!(got == 0, exact < 500);
                assert!(u128::from(got) * 1000 <= exact + 500);
                assert!(u128::from(got) * 1000 + 500 >= exact);
                // Monotone in weight.
                assert!(got >= prev);
                prev = got;
                // psi <= W in the 0..=1 sense up to half an LSB of rounding.
                let w_q16 = ((2 * u128::from(ONE16) * u128::from(w) + 1000) / 2000) as u16;
                assert!(got <= w_q16);
            }
        }
    }
    // Golden formula edge W = 0.9: 30840 * 900 / 1000 = 27756 exactly.
    assert_eq!(psi(Frac16(30840), Frac16(32768), Milli(900)).0, 27756);
    assert_eq!(psi(Frac16(30840), Frac16(30840), Milli(900)).0, 27756);
    // Weight above the legal range clamps to 1000.
    assert_eq!(psi(Frac16(1000), Frac16(2000), Milli(5000)), Frac16(1000));
    // Monotone in c_i and c_j.
    let mut prev_i = 0u16;
    for &ci in &cs {
        let got = psi(Frac16(ci), Frac16(12345), Milli(900)).0;
        assert!(got >= prev_i);
        prev_i = got;
    }
}

// --------------------------------------------------------------------------- tables

#[test]
fn weight_table_goldens_and_redaction() {
    let table = WeightTable::v1();
    let expected = [
        (EdgeKind::Child, 900, 1, 4),
        (EdgeKind::FlowNext, 800, 2, 5),
        (EdgeKind::LabelledBy, 950, 0, 1),
        (EdgeKind::DescribedBy, 900, 0, 0),
        (EdgeKind::Controls, 850, 0, 2),
        (EdgeKind::FlowsTo, 800, 0, 3),
        (EdgeKind::GeomBelow, 500, 2, 6),
        (EdgeKind::GeomRightOf, 500, 2, 7),
    ];
    for (kind, prior, tier, priority) in expected {
        let row = table.row(kind).expect("row");
        assert_eq!(row.prior.0, prior);
        assert_eq!(row.tier, tier);
        assert_eq!(row.priority, priority);
        assert_eq!(table.prior(kind).0, prior);
        assert_eq!(table.tier(kind), tier);
        assert_eq!(table.priority(kind), priority);
    }
    let known = node(SemRole::Paragraph, 1, 0, 0);
    let unknown = node_raw(SemRole::Paragraph as u16, 0, false, 1, 0, 0);
    let redacted = node_raw(SemRole::Paragraph as u16, flags_known(), true, 0, 0, 0);
    assert!(struct_known(&known));
    assert!(!struct_known(&unknown));
    // W = 0.9 exact golden (DescribedBy prior 900, both struct_known).
    assert_eq!(
        table.edge_weight(EdgeKind::DescribedBy, &known, &known).0,
        900
    );
    // Child and DescribedBy share prior 900; c_struct 750 yields 675.
    assert_eq!(table.edge_weight(EdgeKind::Child, &known, &unknown).0, 675);
    assert_eq!(
        table.edge_weight(EdgeKind::DescribedBy, &known, &known).0,
        900
    );
    // LabelledBy 950 * 750 / 1000 = 712.5 -> round half up 713.
    assert_eq!(
        table.edge_weight(EdgeKind::LabelledBy, &known, &unknown).0,
        713
    );
    // Redacted endpoints zero the weight.
    assert_eq!(
        table.edge_weight(EdgeKind::LabelledBy, &redacted, &known).0,
        0
    );
    assert_eq!(table.edge_weight(EdgeKind::Child, &known, &redacted).0, 0);
    // Clamp lower bound 1 for non-redacted weak structural factors.
    assert_eq!(table.weight_from_struct(EdgeKind::GeomBelow, Milli(1)).0, 1);
    assert_eq!(table.weight_from_struct(EdgeKind::Child, Milli(0)).0, 1);
    assert_eq!(
        table.weight_from_struct(EdgeKind::Child, Milli(1000)).0,
        900
    );
}

#[test]
fn requirement_table_classes_and_precedence() {
    let table = RequirementTable::v1();
    assert_eq!(table.version, "req.v1");
    let scored = |role: SemRole, n: u16, d: u16, t: u32| table.evaluate(&node(role, n, d, t));
    assert_eq!(
        scored(SemRole::Paragraph, 1, 0, 0),
        RequirementDecision::Scored {
            class: ReqClass::TextContent,
            req: [1000, 100, 0]
        }
    );
    assert_eq!(
        scored(SemRole::Heading, 0, 0, 5),
        RequirementDecision::Scored {
            class: ReqClass::TextContent,
            req: [1000, 100, 0]
        }
    );
    assert_eq!(
        scored(SemRole::Code, 2, 0, 0),
        RequirementDecision::Scored {
            class: ReqClass::Code,
            req: [1000, 300, 0]
        }
    );
    assert_eq!(
        scored(SemRole::Code, 0, 0, 0),
        RequirementDecision::Excluded
    );
    assert_eq!(
        scored(SemRole::Cell, 0, 0, 1),
        RequirementDecision::Scored {
            class: ReqClass::TableStructure,
            req: [700, 600, 200]
        }
    );
    assert_eq!(
        scored(SemRole::Math, 0, 0, 1),
        RequirementDecision::Scored {
            class: ReqClass::Math,
            req: [500, 800, 200]
        }
    );
    assert_eq!(
        scored(SemRole::Figure, 0, 3, 0),
        RequirementDecision::Scored {
            class: ReqClass::FigureDescribed,
            req: [800, 200, 0]
        }
    );
    assert_eq!(
        scored(SemRole::Img, 4, 0, 0),
        RequirementDecision::Scored {
            class: ReqClass::FigureNameOnly,
            req: [800, 200, 200]
        }
    );
    assert_eq!(
        scored(SemRole::Figure, 0, 0, 0),
        RequirementDecision::Scored {
            class: ReqClass::FigureUndescribed,
            req: [0, 0, 1000]
        }
    );
    // Unknown role (0) is structural only without content; with content it is fallback text.
    assert_eq!(
        table.evaluate(&node(SemRole::Unknown, 0, 0, 0)),
        RequirementDecision::Excluded
    );
    assert_eq!(
        scored(SemRole::Unknown, 1, 0, 0),
        RequirementDecision::Scored {
            class: ReqClass::FallbackText,
            req: [1000, 100, 0]
        }
    );
    // Structural containers are excluded even with content.
    assert_eq!(
        table.evaluate(&node(SemRole::Generic, 5, 5, 5)),
        RequirementDecision::Excluded
    );
    // Any other role falls back on content.
    assert_eq!(
        table.evaluate(&node_raw(200, flags_known(), false, 1, 0, 0)),
        RequirementDecision::Scored {
            class: ReqClass::FallbackText,
            req: [1000, 100, 0]
        }
    );
    assert_eq!(
        table.evaluate(&node_raw(200, flags_known(), false, 0, 0, 0)),
        RequirementDecision::Excluded
    );
    // Unknown != Absent: unfetched states are Unknown, not scored; fetched empty figure scored.
    assert_eq!(
        table.evaluate(&node_raw(SemRole::Figure as u16, 0, false, 0, 0, 0)),
        RequirementDecision::Unknown
    );
    // Redacted precedes everything.
    assert_eq!(
        table.evaluate(&node_raw(SemRole::Figure as u16, 0, true, 0, 0, 0)),
        RequirementDecision::Redacted
    );
    assert_eq!(
        table.evaluate(&node_raw(
            SemRole::Figure as u16,
            flags_known(),
            true,
            0,
            3,
            0
        )),
        RequirementDecision::Redacted
    );
    // Codes and names are complete stable maps.
    for class in ReqClass::ALL {
        assert_eq!(ReqClass::from_code(class.code()), Some(class));
        assert!(!class.name().is_empty());
    }
    for status in CoverageStatus::ALL {
        assert_eq!(CoverageStatus::from_code(status.code()), Some(status));
        assert!(!status.name().is_empty());
    }
    assert!(CoverageStatus::Covered.is_scored());
    assert!(!CoverageStatus::Unknown.is_scored());
    // Conditions.
    let f = node(SemRole::Figure, 2, 3, 4);
    assert!(MatchCondition::Any.matches(&f));
    assert!(MatchCondition::HasDescription.matches(&f));
    assert!(!MatchCondition::NoDescriptionHasName.matches(&f));
    assert!(!MatchCondition::NoDescriptionNoName.matches(&f));
    assert!(MatchCondition::HasContent.matches(&f));
    assert!(!MatchCondition::NoContent.matches(&f));
}

#[test]
fn classify_statuses_and_no_channels() {
    let table = RequirementTable::v1();
    let one = ctx_one();
    let theta = Frac16::HALF;
    // Covered under speech+braille and under speech only.
    let text = node(SemRole::Paragraph, 3, 0, 0);
    let c = classify(
        &text,
        &[Milli::ONE, Milli::ONE, Milli::ZERO],
        &one,
        theta,
        &table,
    );
    assert_eq!(c.status, CoverageStatus::Covered);
    assert_eq!(c.phi.0, 65535);
    let c = classify(
        &text,
        &[Milli::ONE, Milli::ZERO, Milli::ZERO],
        &one,
        theta,
        &table,
    );
    assert_eq!(c.status, CoverageStatus::Covered);
    assert_eq!(c.phi.0, 59577);
    // Math under speech only is Partial (21845 < 32768).
    let math = node(SemRole::Math, 0, 0, 4);
    let c = classify(
        &math,
        &[Milli::ONE, Milli::ZERO, Milli::ZERO],
        &one,
        theta,
        &table,
    );
    assert_eq!(c.status, CoverageStatus::Partial);
    assert_eq!(c.phi.0, 21845);
    assert_eq!(c.req[0].0, 500);
    // Theta boundary is `phi >= theta` (Covered) vs `< theta` (Partial).
    let at = classify(
        &math,
        &[Milli::ONE, Milli::ZERO, Milli::ZERO],
        &one,
        Frac16(21845),
        &table,
    );
    assert_eq!(at.status, CoverageStatus::Covered);
    let below = classify(
        &math,
        &[Milli::ONE, Milli::ZERO, Milli::ZERO],
        &one,
        Frac16(21846),
        &table,
    );
    assert_eq!(below.status, CoverageStatus::Partial);
    // Undescribed figure is Uncovered; layout has no output channel in 0.6.0.
    let fig = node(SemRole::Figure, 0, 0, 0);
    let c = classify(
        &fig,
        &[Milli::ONE, Milli::ONE, Milli::ZERO],
        &one,
        theta,
        &table,
    );
    assert_eq!(c.status, CoverageStatus::Uncovered);
    assert_eq!(c.req.map(Milli::clamped_value), [0, 0, 1000]);
    assert_eq!(c.phi.0, 0);
    // No active channel: scored nodes are Uncovered with phi 0 (never division by zero).
    let no = classify(&text, &[Milli::ZERO; 3], &one, theta, &table);
    assert_eq!(no.status, CoverageStatus::Uncovered);
    assert_eq!(no.phi.0, 0);
    // Structural / redacted / unknown are not scored even with no channel.
    let group = node(SemRole::Group, 0, 0, 0);
    assert_eq!(
        classify(&group, &[Milli::ZERO; 3], &one, theta, &table).status,
        CoverageStatus::ExcludedStructural
    );
    let redacted = node_raw(SemRole::TextBox as u16, flags_known(), true, 0, 0, 0);
    assert_eq!(
        classify(&redacted, &[Milli::ZERO; 3], &one, theta, &table).status,
        CoverageStatus::Redacted
    );
    let unknown = node_raw(SemRole::Paragraph as u16, 0, false, 3, 0, 0);
    assert_eq!(
        classify(&unknown, &[Milli::ONE; 3], &one, theta, &table).status,
        CoverageStatus::Unknown
    );
    // Endpoint coverage helper.
    assert_eq!(
        endpoint_coverage(CoverageStatus::Covered, Frac16(123)),
        Frac16(123)
    );
    assert_eq!(
        endpoint_coverage(CoverageStatus::Partial, Frac16(1)),
        Frac16(1)
    );
    assert_eq!(
        endpoint_coverage(CoverageStatus::Uncovered, Frac16(0)),
        Frac16(0)
    );
    assert_eq!(
        endpoint_coverage(CoverageStatus::ExcludedStructural, Frac16(0)),
        Frac16::ONE
    );
    assert_eq!(
        endpoint_coverage(CoverageStatus::Redacted, Frac16(65535)),
        Frac16::ZERO
    );
    assert_eq!(
        endpoint_coverage(CoverageStatus::Unknown, Frac16(65535)),
        Frac16::ZERO
    );
}

// --------------------------------------------------------------------------- build_field

#[test]
fn build_field_summary_and_chooser_lists() {
    let nodes = vec![
        node(SemRole::Paragraph, 5, 0, 0), // 0 covered
        node(SemRole::Group, 0, 0, 0),     // 1 excluded structural
        node(SemRole::Math, 0, 0, 4),      // 2 partial
        node(SemRole::Figure, 0, 0, 0),    // 3 uncovered
        node(SemRole::Img, 0, 3, 0),       // 4 covered (figure described)
        node_raw(SemRole::TextBox as u16, flags_known(), true, 0, 0, 0), // 5 redacted
        node_raw(SemRole::Paragraph as u16, 0, false, 3, 0, 0), // 6 unknown
    ];
    let graph = snapshot(nodes, &[]);
    let params = FieldParams::v1();
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(field.meta.schema, FIELD_SCHEMA);
    assert_eq!(field.meta.scope, GraphScope::Desktop);
    assert_eq!(field.meta.revision, 1);
    assert_eq!(field.meta.epoch, Epoch(1));
    assert!(!field.meta.truncated);
    assert_eq!(field.meta.channels_mask, 1);
    assert_eq!(field.meta.availability, [1000, 0, 0]);
    assert_eq!(field.meta.context, [1000, 1000, 1000]);
    assert_eq!(field.meta.params.theta_q16, 32768);
    assert_eq!(field.meta.params.lambda_milli, 150);
    assert_eq!(field.meta.params.max_hops, 2);
    assert_eq!(field.node_count(), 7);
    assert_eq!(field.edge_count(), 0);

    let summary = &field.summary;
    let st = |s: CoverageStatus| summary.counts_by_status[usize::from(s.code())];
    assert_eq!(st(CoverageStatus::Covered), 2);
    assert_eq!(st(CoverageStatus::Partial), 1);
    assert_eq!(st(CoverageStatus::Uncovered), 1);
    assert_eq!(st(CoverageStatus::ExcludedStructural), 1);
    assert_eq!(st(CoverageStatus::Redacted), 1);
    assert_eq!(st(CoverageStatus::Unknown), 1);
    assert_eq!(&*summary.covered, &[0, 4]);
    assert_eq!(&*summary.partial, &[2]);
    assert_eq!(&*summary.uncovered, &[3]);
    assert_eq!(&*summary.unknown, &[6]);
    assert_eq!(summary.scored_count(), 4);
    assert_eq!(summary.total_count(), 7);
    assert_eq!(
        summary.counts_by_class[ReqClass::TextContent.code() as usize],
        1
    );
    assert_eq!(summary.counts_by_class[ReqClass::Math.code() as usize], 1);
    assert_eq!(
        summary.counts_by_class[ReqClass::FigureDescribed.code() as usize],
        1
    );
    assert_eq!(
        summary.counts_by_class[ReqClass::FigureUndescribed.code() as usize],
        1
    );
    assert_eq!(summary.counts_by_class[ReqClass::None.code() as usize], 3);

    // Chooser order: Uncovered, Partial, Unknown, Covered.
    let cats = summary.chooser_categories();
    let order: Vec<CoverageCategory> = cats.iter().map(|c| c.category).collect();
    assert_eq!(
        order,
        vec![
            CoverageCategory::Uncovered,
            CoverageCategory::Partial,
            CoverageCategory::Unknown,
            CoverageCategory::Covered
        ]
    );
    assert_eq!(
        COVERAGE_CATEGORIES,
        [
            cats[0].category,
            cats[1].category,
            cats[2].category,
            cats[3].category
        ]
    );
    assert_eq!(cats[0].entries, &[3]);
    assert_eq!(cats[1].entries, &[2]);
    assert_eq!(cats[2].entries, &[6]);
    assert_eq!(cats[3].entries, &[0, 4]);
    assert_eq!(summary.list(CoverageCategory::Uncovered), &[3]);
    assert_eq!(summary.page(CoverageCategory::Covered, 0, 1), &[0]);
    assert_eq!(summary.page(CoverageCategory::Covered, 1, 10), &[4]);
    assert!(summary.page(CoverageCategory::Covered, 2, 1).is_empty());
    assert!(summary.page(CoverageCategory::Covered, 0, 0).is_empty());
    assert!(
        summary
            .page(CoverageCategory::Covered, usize::MAX, usize::MAX)
            .is_empty()
    );

    // Node fields and identities.
    let n0 = field.node(0).expect("node 0");
    assert_eq!(n0.status_enum(), Some(CoverageStatus::Covered));
    assert_eq!(n0.class_enum(), Some(ReqClass::TextContent));
    assert_eq!(n0.req, [1000, 100, 0]);
    assert_eq!(n0.phi, 59577);
    assert_eq!(n0.alternative(), None);
    let n5 = field.node(5).expect("node 5");
    assert_eq!(n5.status_enum(), Some(CoverageStatus::Redacted));
    assert_eq!(n5.req, [0, 0, 0]);
    assert_eq!(n5.phi, 0);
    assert_eq!(field.identities[5].role, SemRole::TextBox as u16);
    assert!(field.identities[5].redacted);
    assert_eq!(field.node(99).map(|n| n.phi), None);
    assert_eq!(field.identities.len(), 7);
}

#[test]
fn build_field_empty_and_malformed_graphs() {
    let empty = snapshot(Vec::new(), &[]);
    let params = FieldParams::v1();
    let field = build_field(&empty, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(field.node_count(), 0);
    assert_eq!(field.edge_count(), 0);
    assert_eq!(&*field.edge_offsets, &[0]);
    assert_eq!(&*field.rev_offsets, &[0]);
    assert_eq!(field.summary.total_count(), 0);
    assert_eq!(
        select_configuration(&field, &params),
        ConfigDiag::NoPresentable
    );
    let no_channels = build_field(&empty, avail(0, 0, 0), ctx_one(), &params);
    assert_eq!(
        select_configuration(&no_channels, &params),
        ConfigDiag::NoChannels
    );
    let jsonl = String::from_utf8(to_jsonl(&field)).unwrap();
    assert_eq!(jsonl.lines().count(), 1);
    assert!(jsonl.starts_with("{\"kind\":\"field\""));
    assert!(jsonl.contains("\"channels\":\"speech\""));
    let ex = explain(&field, &params);
    assert_eq!(ex.node_count, 0);
    assert_eq!(ex.edge_count, 0);
    assert_eq!(ex.configuration, ConfigDiag::NoPresentable);

    // Single node, no edges.
    let single = build_field(
        &snapshot(vec![node(SemRole::Paragraph, 2, 0, 0)], &[]),
        avail(1000, 0, 0),
        ctx_one(),
        &params,
    );
    assert_eq!(single.node_count(), 1);
    assert_eq!(single.alternative(0), None);
    let ConfigDiag::Computed { best, subsets, .. } = select_configuration(&single, &params) else {
        panic!("expected computed");
    };
    assert_eq!(best, ChannelMask::single(Channel::Speech));
    assert_eq!(subsets.len(), 1);

    // Malformed snapshot: out-of-range target, short arrays, wrong offsets — never panics.
    let mut graph = snapshot(
        vec![
            node(SemRole::Paragraph, 1, 0, 0),
            node(SemRole::Group, 0, 0, 0),
        ],
        &[],
    );
    graph.edge_offsets = Arc::from(vec![0u32, 2, 2]);
    graph.edge_targets = Arc::from(vec![99u32, 1]);
    graph.edge_kinds = Arc::from(vec![EdgeKind::Child, EdgeKind::Child]);
    graph.truncated = true;
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    assert!(field.meta.truncated);
    // Edge 0 -> 99 invalid (skipped); edge 0 -> 1 valid (group structural).
    assert_eq!(field.edge_count(), 1);
    assert_eq!(field.edge_targets[0], 1);
    assert_eq!(field.edge_offsets.as_ref(), &[0, 1, 1]);
    assert_eq!(field.incoming(1).collect::<Vec<_>>(), vec![(0, 0)]);
    assert_eq!(field.outgoing(0).count(), 1);
    assert_eq!(field.outgoing(99).count(), 0);
    assert_eq!(field.incoming(99).count(), 0);
}

#[test]
fn build_field_edges_weights_psi_and_redaction() {
    let nodes = vec![
        node(SemRole::Paragraph, 2, 0, 0), // 0 covered
        node(SemRole::Group, 0, 0, 0),     // 1 structural (struct_known true)
        node_raw(SemRole::TextBox as u16, flags_known(), true, 0, 0, 0), // 2 redacted
        node_raw(SemRole::Paragraph as u16, 0, false, 2, 0, 0), // 3 unknown (struct_known false)
        node(SemRole::Figure, 0, 0, 0),    // 4 uncovered
    ];
    let edges = [
        (0, 1, EdgeKind::Child),
        (0, 2, EdgeKind::DescribedBy),
        (0, 3, EdgeKind::LabelledBy),
        (0, 4, EdgeKind::Child),
    ];
    let graph = snapshot(nodes, &edges);
    let params = FieldParams::v1();
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(field.edge_count(), 4);
    // Edge 0->1: both known, child prior 900, psi = min(59577, 65535)*900/1000 = 53619.
    assert_eq!(field.edge_weight[0], 900);
    assert_eq!(field.edge_psi[0], 53619);
    // Edge 0->2: redacted endpoint -> weight 0, psi 0.
    assert_eq!(field.edge_weight[1], 0);
    assert_eq!(field.edge_psi[1], 0);
    // Edge 0->3: unknown endpoint -> c_struct 750 (LabelledBy 950 -> 713), psi 0.
    assert_eq!(field.edge_weight[2], 713);
    assert_eq!(field.edge_psi[2], 0);
    // Edge 0->4: uncovered endpoint c = phi = 0 -> psi 0, weight still 900.
    assert_eq!(field.edge_weight[3], 900);
    assert_eq!(field.edge_psi[3], 0);
    // Reverse CSR: all four edges target nodes 1..4 from source 0.
    for (target, edge_idx) in [(1u32, 0u32), (2, 1), (3, 2), (4, 3)] {
        let incoming: Vec<(u32, u32)> = field.incoming(target).collect();
        assert_eq!(incoming, vec![(0, edge_idx)]);
    }
    assert_eq!(field.incoming(0).count(), 0);
    // Redacted node is excluded from status lists but counted, never a target for alternatives.
    assert_eq!(
        field.summary.counts_by_status[CoverageStatus::Redacted.code() as usize],
        1
    );
    assert!(!field.summary.covered.contains(&2));
    assert!(!field.summary.uncovered.contains(&2));
    assert_eq!(field.node(2).unwrap().req, [0, 0, 0]);
    assert_eq!(field.node(2).unwrap().phi, 0);
    // Redacted/unknown/structural/uncovered nodes have no alternative.
    for i in 1..=4u32 {
        assert_eq!(
            field.alternative(i),
            None,
            "node {i} must have no alternative"
        );
    }
}

#[test]
fn build_field_truncated_flag_and_out_of_range_inputs() {
    let graph = snapshot(vec![node(SemRole::Paragraph, 1, 0, 0)], &[]);
    let params = FieldParams::v1();
    let field = build_field(
        &graph,
        [Milli(u16::MAX), Milli(u16::MAX), Milli(u16::MAX)],
        [Milli(u16::MAX), Milli(0), Milli(u16::MAX)],
        &params,
    );
    assert_eq!(field.meta.availability, [1000, 1000, 1000]);
    assert_eq!(field.meta.context, [1000, 0, 1000]);
    assert_eq!(field.meta.channels_mask, 0b111);
    // Braille context is 0, so only the speech requirement contributes (10/11 -> 59577).
    assert_eq!(field.node(0).unwrap().phi, 59577);
    let mut truncated = snapshot(vec![node(SemRole::Paragraph, 1, 0, 0)], &[]);
    truncated.truncated = true;
    let field = build_field(&truncated, avail(1000, 0, 0), ctx_one(), &params);
    assert!(field.meta.truncated);
}

// --------------------------------------------------------------------------- alternatives

fn math_partial_node() -> NodeFeatures {
    node(SemRole::Math, 0, 0, 4)
}

fn paragraph_covered_node() -> NodeFeatures {
    node(SemRole::Paragraph, 1, 0, 0)
}

#[test]
fn alternatives_direct_tier_psi_and_max_hops() {
    // Node 0 Math Partial under speech only (phi 21845); 1 and 2 covered paragraphs;
    // 3 structural group; 4 structural group.
    let nodes = vec![
        math_partial_node(),
        paragraph_covered_node(),
        paragraph_covered_node(),
        node(SemRole::Group, 0, 0, 0),
        node(SemRole::Group, 0, 0, 0),
    ];
    // Semantic DescribedBy to 2 vs containment Child to 1: tier wins.
    let graph = snapshot(
        nodes.clone(),
        &[(0, 1, EdgeKind::Child), (0, 2, EdgeKind::DescribedBy)],
    );
    let params = FieldParams::v1();
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(
        field.node(0).unwrap().status_enum(),
        Some(CoverageStatus::Partial)
    );
    let alt = field.alternative(0).expect("alt");
    assert_eq!(
        alt,
        Alternative {
            target: 2,
            hops: 1,
            kind: EdgeKind::DescribedBy
        }
    );
    assert_eq!(field.alternative(1), None);
    assert_eq!(field.alternative(2), None);
    assert_eq!(field.alternative(3), None);

    // Adding a higher-psi tier-0 LabelledBy edge to node 1 changes the winner to target 1.
    let graph = snapshot(
        nodes.clone(),
        &[
            (0, 1, EdgeKind::Child),
            (0, 1, EdgeKind::LabelledBy),
            (0, 2, EdgeKind::DescribedBy),
        ],
    );
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    let alt = field.alternative(0).expect("alt");
    assert_eq!(
        alt,
        Alternative {
            target: 1,
            hops: 1,
            kind: EdgeKind::LabelledBy
        }
    );

    // Equal metrics on two targets: smaller target index wins.
    let graph = snapshot(
        nodes.clone(),
        &[(0, 1, EdgeKind::Child), (0, 2, EdgeKind::Child)],
    );
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(
        field.alternative(0),
        Some(Alternative {
            target: 1,
            hops: 1,
            kind: EdgeKind::Child
        })
    );

    // Two hops through a transparent structural container: 0 -> 3 -> 1.
    let graph = snapshot(
        nodes.clone(),
        &[(0, 3, EdgeKind::Child), (1, 3, EdgeKind::Child)],
    );
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(
        field.alternative(0),
        Some(Alternative {
            target: 1,
            hops: 2,
            kind: EdgeKind::Child
        })
    );
    assert_eq!(
        field.alternative(3),
        None,
        "structural nodes are never targets"
    );

    // max_hops = 1 disables the second pass; max_hops = 0 disables everything.
    let mut one_hop = FieldParams::v1();
    one_hop.max_hops = 1;
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &one_hop);
    assert_eq!(field.alternative(0), None);
    let mut zero_hop = FieldParams::v1();
    zero_hop.max_hops = 0;
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &zero_hop);
    assert_eq!(field.alternative(0), None);
    // Above the hard limit clamps to 2.
    let mut clamped = FieldParams::v1();
    clamped.max_hops = 255;
    assert_eq!(clamped.sanitized().max_hops, MAX_ALT_HOPS);
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &clamped);
    assert_eq!(field.alternative(0).map(|a| a.hops), Some(2));

    // Three hops are never taken: 0 -> 3 -> 4 -> 1.
    let graph = snapshot(
        nodes,
        &[
            (0, 3, EdgeKind::Child),
            (3, 4, EdgeKind::Child),
            (1, 4, EdgeKind::Child),
        ],
    );
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(field.alternative(0), None);
}

#[test]
fn alternatives_are_partial_only_and_uncovered_stays_no_alternative_beside_covered() {
    // ADR-0036 r1.1 (MF-3 resolution): psi is unchanged and only Partial nodes store an
    // alternative. An Uncovered node has psi=0 on incident edges and must keep
    // alt_target = u32::MAX even when a Covered node is one DescribedBy hop away.
    let nodes = vec![
        node(SemRole::Figure, 0, 0, 0), // 0 uncovered (req layout only)
        paragraph_covered_node(),       // 1 covered, DescribedBy neighbour
    ];
    let graph = snapshot(nodes, &[(0, 1, EdgeKind::DescribedBy)]);
    let params = FieldParams::v1();
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(
        field.node(0).unwrap().status_enum(),
        Some(CoverageStatus::Uncovered)
    );
    assert_eq!(field.edge_psi[0], 0);
    assert_eq!(field.alternative(0), None);
    assert_eq!(field.node(0).unwrap().alt_target, u32::MAX);
    assert_eq!(field.node(0).unwrap().alt_hops, 0);
    // Covered nodes also never store an alternative.
    assert_eq!(field.node(1).unwrap().alt_target, u32::MAX);
    assert_eq!(field.alternative(1), None);

    // A Partial node beside the same Covered target still gets its alternative.
    let partial_field = {
        let nodes = vec![math_partial_node(), paragraph_covered_node()];
        let graph = snapshot(nodes, &[(0, 1, EdgeKind::DescribedBy)]);
        build_field(&graph, avail(1000, 0, 0), ctx_one(), &params)
    };
    assert_eq!(
        partial_field.node(0).unwrap().status_enum(),
        Some(CoverageStatus::Partial)
    );
    assert_eq!(
        partial_field.alternative(0),
        Some(Alternative {
            target: 1,
            hops: 1,
            kind: EdgeKind::DescribedBy,
        })
    );
}

#[test]
fn alternative_key_comparator_and_kind_priorities() {
    use crate::alternative::AltBest;
    let base = AltBest {
        tier: 0,
        min_phi: 100,
        min_psi: 100,
        hops: 1,
        target: 5,
        kind_seq: [0, 0],
        first_kind: 3,
    };
    let better_tier = AltBest {
        tier: 1,
        min_phi: 65535,
        min_psi: 65535,
        ..base
    };
    assert!(base.is_better_than(&better_tier));
    let lower_phi = AltBest {
        min_phi: 99,
        ..base
    };
    assert!(base.is_better_than(&lower_phi));
    let lower_psi = AltBest {
        min_psi: 99,
        ..base
    };
    assert!(base.is_better_than(&lower_psi));
    let more_hops = AltBest { hops: 2, ..base };
    assert!(base.is_better_than(&more_hops));
    let higher_target = AltBest { target: 6, ..base };
    assert!(base.is_better_than(&higher_target));
    let worse_kind = AltBest {
        kind_seq: [1, 0],
        ..base
    };
    assert!(base.is_better_than(&worse_kind));
    assert!(!base.is_better_than(&base));
    // Within-tier kind priority: DescribedBy < LabelledBy < Controls < FlowsTo (lower wins).
    let table = WeightTable::v1();
    let priorities = [
        EdgeKind::DescribedBy,
        EdgeKind::LabelledBy,
        EdgeKind::Controls,
        EdgeKind::FlowsTo,
    ]
    .map(|k| table.priority(k));
    assert_eq!(priorities, [0, 1, 2, 3]);
    assert!(priorities.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(table.tier(EdgeKind::DescribedBy), 0);
    assert_eq!(table.tier(EdgeKind::Child), 1);
    assert_eq!(table.tier(EdgeKind::FlowNext), 2);
    // Edge kind ordinal decoding is total over 0..=7.
    for ordinal in 0..=7u8 {
        let kind = edge_kind_from_ordinal(ordinal).expect("kind");
        assert_eq!(kind.ordinal(), ordinal);
    }
    assert_eq!(edge_kind_from_ordinal(8), None);
}

#[test]
fn alternatives_never_target_redacted_or_unknown() {
    let nodes = vec![
        math_partial_node(),                                             // 0 partial
        node_raw(SemRole::TextBox as u16, flags_known(), true, 0, 0, 0), // 1 redacted
        node_raw(SemRole::Paragraph as u16, 0, false, 1, 0, 0),          // 2 unknown
    ];
    let graph = snapshot(
        nodes,
        &[(0, 1, EdgeKind::DescribedBy), (0, 2, EdgeKind::LabelledBy)],
    );
    let params = FieldParams::v1();
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(field.edge_psi[0], 0);
    assert_eq!(field.edge_psi[1], 0);
    assert_eq!(field.alternative(0), None);
    // Export never exposes hidden status for redacted: status redacted, zero req/phi/psi.
    let jsonl = String::from_utf8(to_jsonl(&field)).unwrap();
    assert!(jsonl.contains("\"status\":\"redacted\""));
    assert!(jsonl.contains("\"status\":\"unknown\""));
    assert!(!jsonl.contains("alternative-hidden"));
}

// --------------------------------------------------------------------------- configuration

fn raw_best_from_subsets(field: &FieldSnapshot, params: &FieldParams) -> Option<ChannelMask> {
    let ConfigDiag::Computed { subsets, .. } = select_configuration(field, params) else {
        return None;
    };
    let lambda = params.sanitized().lambda.clamped_value();
    let mut best_key: Option<(i128, i64, i64)> = None;
    let mut mask = None;
    for s in &subsets {
        let raw = 1000i128 * i128::from(s.sum_phi_q16)
            - i128::from(lambda) * i128::from(s.channels) * i128::from(ONE16);
        let key = (raw, -i64::from(s.channels), -i64::from(s.mask.bits()));
        if best_key.is_none_or(|cur| key > cur) {
            best_key = Some(key);
            mask = Some(s.mask);
        }
    }
    mask
}

#[test]
fn config_golden_diagnostics_and_no_presentable() {
    let params = FieldParams::v1();
    // ADR-0036 §3.5 diagnostic example: paragraph r = (1000, 100, 0), u = (1000, 1000, 0).
    let graph = snapshot(vec![node(SemRole::Paragraph, 1, 0, 0)], &[]);
    let field = build_field(&graph, avail(1000, 1000, 0), ctx_one(), &params);
    let diag = select_configuration(&field, &params);
    let ConfigDiag::Computed {
        best,
        a2_best,
        subsets,
        benefits,
    } = &diag
    else {
        panic!("expected computed");
    };
    assert_eq!(best.bits(), 1);
    assert_eq!(a2_best.bits(), 1);
    assert_eq!(subsets.len(), 3);
    let scores: Vec<(u8, i128)> = subsets.iter().map(|s| (s.mask.bits(), s.score)).collect();
    assert_eq!(scores[0].0, 1);
    assert_eq!(scores[0].1, 49_746_750);
    assert_eq!(scores[1].0, 2);
    assert_eq!(scores[1].1, -3_872_250);
    assert_eq!(scores[2].0, 3);
    assert_eq!(scores[2].1, 45_874_500);
    assert_eq!(
        subsets
            .iter()
            .find(|s| s.mask.bits() == 1)
            .unwrap()
            .sum_phi_q16,
        59577
    );
    assert_eq!(
        subsets
            .iter()
            .find(|s| s.mask.bits() == 3)
            .unwrap()
            .sum_phi_q16,
        65535
    );
    assert_eq!(
        benefits[0],
        ChannelBenefit {
            channel: Channel::Speech,
            active: true,
            a_milli: Some(909),
            a_q32: Some(3_904_515_724),
            margin_milli: Some(759),
            exceeds_lambda: Some(true),
        }
    );
    assert_eq!(
        benefits[1],
        ChannelBenefit {
            channel: Channel::Braille,
            active: true,
            a_milli: Some(91),
            a_q32: Some(390_451_572),
            margin_milli: Some(-59),
            exceeds_lambda: Some(false),
        }
    );
    assert_eq!(
        benefits[2],
        ChannelBenefit {
            channel: Channel::Layout,
            active: false,
            a_milli: None,
            a_q32: None,
            margin_milli: None,
            exceeds_lambda: None,
        }
    );
    assert_eq!(
        select_configuration_a2(&field, &params),
        Some(ChannelMask::single(Channel::Speech))
    );
    // Diagnostic only: nothing in the field metadata or availability changes.
    assert_eq!(field.meta.availability, [1000, 1000, 0]);
    assert_eq!(diag.best(), Some(ChannelMask::single(Channel::Speech)));
    assert_eq!(diag.a2_best(), Some(ChannelMask::single(Channel::Speech)));
    assert!(diag.benefits().is_some());

    // No covered node under M_cur -> NoPresentable.
    let graph = snapshot(vec![node(SemRole::Figure, 0, 0, 0)], &[]);
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(
        select_configuration(&field, &params),
        ConfigDiag::NoPresentable
    );
    assert_eq!(select_configuration_a2(&field, &params), None);
    // Structural-only scope is also NoPresentable.
    let graph = snapshot(vec![node(SemRole::Group, 0, 0, 0)], &[]);
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(
        select_configuration(&field, &params),
        ConfigDiag::NoPresentable
    );
    // No active channel takes precedence -> NoChannels.
    let field = build_field(&graph, avail(0, 0, 0), ctx_one(), &params);
    assert_eq!(
        select_configuration(&field, &params),
        ConfigDiag::NoChannels
    );
    assert_eq!(select_configuration_a2(&field, &params), None);
    let graph = snapshot(vec![node(SemRole::Paragraph, 1, 0, 0)], &[]);
    let field = build_field(&graph, avail(0, 0, 0), ctx_one(), &params);
    assert_eq!(
        select_configuration(&field, &params),
        ConfigDiag::NoChannels
    );
}

#[test]
fn config_mean_vs_raw_replication_tie_breaking_and_exact_a2() {
    let params = FieldParams::v1();
    // P3: mean-normalised M* is invariant under replication; raw Eq. (7) changes.
    let one = synthetic_field(&[[1000, 100, 0]], [1000, 1000, 0], [1000; 3], 32768, 150);
    let four = synthetic_field(&[[1000, 100, 0]; 4], [1000, 1000, 0], [1000; 3], 32768, 150);
    assert_eq!(
        select_configuration(&one, &params).best(),
        Some(ChannelMask::single(Channel::Speech))
    );
    assert_eq!(
        select_configuration(&four, &params).best(),
        Some(ChannelMask::single(Channel::Speech))
    );
    assert_eq!(
        raw_best_from_subsets(&one, &params),
        Some(ChannelMask::single(Channel::Speech))
    );
    assert_eq!(
        raw_best_from_subsets(&four, &params),
        Some(ChannelMask::single(Channel::Speech).with(Channel::Braille))
    );

    // Exact representable inputs: r = (85, 170, 0) over R = 255; lambda 0.5.
    let exact = synthetic_field(&[[85, 170, 0]], [1000, 1000, 0], [1000; 3], 32768, 500);
    let exact_params = FieldParams {
        lambda: Milli(500),
        ..FieldParams::v1()
    };
    let diag = select_configuration(&exact, &exact_params);
    let ConfigDiag::Computed {
        best,
        a2_best,
        benefits,
        ..
    } = diag
    else {
        panic!("expected computed");
    };
    assert_eq!(best, ChannelMask::single(Channel::Braille));
    assert_eq!(a2_best, best, "A1 == A2 on exact inputs");
    assert_eq!(benefits[0].exceeds_lambda, Some(false));
    assert_eq!(benefits[1].exceeds_lambda, Some(true));
    assert_eq!(benefits[0].a_milli, Some(333));
    assert_eq!(benefits[1].a_milli, Some(667));
    assert_eq!(benefits[0].margin_milli, Some(-167));
    assert_eq!(benefits[1].margin_milli, Some(167));

    // Tie-break: equal singleton scores -> smaller mask (Speech) wins when |M| is equal.
    let tie = synthetic_field(&[[500, 500, 0]], [1000, 1000, 1000], [1000; 3], 32768, 1000);
    let tie_params = FieldParams {
        lambda: Milli(1000),
        ..FieldParams::v1()
    };
    assert_eq!(
        select_configuration(&tie, &tie_params).best(),
        Some(ChannelMask::single(Channel::Speech))
    );
    // Tie-break: smaller |M| wins before mask order (lambda 0, speech covers everything).
    let tie_zero = synthetic_field(&[[1000, 0, 0]], [1000, 1000, 1000], [1000; 3], 32768, 0);
    let zero_params = FieldParams {
        lambda: Milli::ZERO,
        ..FieldParams::v1()
    };
    let ConfigDiag::Computed { best, subsets, .. } = select_configuration(&tie_zero, &zero_params)
    else {
        panic!("expected computed");
    };
    assert_eq!(best, ChannelMask::single(Channel::Speech));
    let max_score = subsets.iter().map(|s| s.score).max().unwrap();
    assert_eq!(subsets.iter().filter(|s| s.score == max_score).count(), 4);
    // A2 tie rule: all A_m <= lambda, argmax with smallest index (speech=speech 1.0).
    assert_eq!(
        select_configuration(&tie_zero, &zero_params).a2_best(),
        Some(ChannelMask::single(Channel::Speech))
    );

    // Degenerate: covered node with zero requirement sum never divides by zero.
    let zero_req = synthetic_field(
        &[[0, 0, 0], [1000, 100, 0]],
        [1000, 0, 0],
        [1000; 3],
        32768,
        150,
    );
    assert_eq!(
        select_configuration(&zero_req, &params).best(),
        Some(ChannelMask::single(Channel::Speech))
    );
}

#[test]
fn config_property_a1_bruteforce_and_a2_agreement() {
    let rng = &mut Lcg::new(0x0600_A11A);
    let req_values = [0u16, 1, 50, 85, 100, 170, 255, 300, 500, 1000];
    let mut computed_cases = 0usize;
    let mut a2_checked = 0usize;
    for _ in 0..300 {
        let n = 1 + rng.below(5) as usize;
        let mut reqs = Vec::with_capacity(n);
        for _ in 0..n {
            reqs.push([
                req_values[rng.below(req_values.len() as u64) as usize],
                req_values[rng.below(req_values.len() as u64) as usize],
                req_values[rng.below(req_values.len() as u64) as usize],
            ]);
        }
        let availability = [
            if rng.below(3) == 0 { 0 } else { 1000 },
            if rng.below(3) == 0 { 0 } else { 1000 },
            if rng.below(4) == 0 { 1000 } else { 0 },
        ];
        let context = [
            if rng.below(2) == 0 { 1000 } else { 500 },
            1000,
            if rng.below(2) == 0 { 1000 } else { 500 },
        ];
        let theta = [0u16, 32768, 65535][rng.below(3) as usize];
        let lambda = [0u16, 1, 150, 500, 900, 1000][rng.below(6) as usize];
        let field = synthetic_field(&reqs, availability, context, theta, lambda);
        let params = FieldParams {
            theta: Frac16(theta),
            lambda: Milli(lambda),
            ..FieldParams::v1()
        };
        let diag = select_configuration(&field, &params);
        let ConfigDiag::Computed {
            best,
            a2_best,
            subsets,
            benefits,
        } = diag.clone()
        else {
            continue;
        };
        computed_cases += 1;
        // A1 must equal an independent brute force over all non-empty subsets of M_cur.
        let av = availability.map(Milli::from_per_mille);
        let cx = context.map(Milli::from_per_mille);
        let m_cur = active_mask(&av);
        let covered: Vec<[Milli; 3]> = field
            .summary
            .covered
            .iter()
            .filter_map(|&i| field.node(i).map(NodeField::req_vec))
            .collect();
        let n_cov = covered.len() as i128;
        let mut brute_best: Option<(i128, u8, u8)> = None;
        let mut brute_count = 0usize;
        for mask_bits in 1u8..=7 {
            let mask = ChannelMask::from_bits(mask_bits);
            if mask.bits() & m_cur.bits() != mask.bits() {
                continue;
            }
            brute_count += 1;
            let sum_phi: i128 = covered
                .iter()
                .map(|r| i128::from(phi(r, &av, &cx, mask).0))
                .sum();
            let score = 1000 * sum_phi
                - i128::from(lambda) * i128::from(mask.count()) * n_cov * i128::from(ONE16);
            let better = match brute_best {
                None => true,
                Some((cur_score, cur_ch, cur_mask)) => {
                    score > cur_score
                        || (score == cur_score
                            && (mask.count() < cur_ch
                                || (mask.count() == cur_ch && mask.bits() < cur_mask)))
                }
            };
            if better {
                brute_best = Some((score, mask.count(), mask.bits()));
            }
        }
        let (brute_score, brute_ch, brute_mask) = brute_best.expect("at least one subset");
        assert_eq!(subsets.len(), brute_count);
        assert_eq!(best.bits(), brute_mask);
        assert!(subsets.iter().any(|s| s.score == brute_score
            && s.channels == brute_ch
            && s.mask.bits() == brute_mask));
        // Subsets are in ascending mask order and complete.
        let masks: Vec<u8> = subsets.iter().map(|s| s.mask.bits()).collect();
        let mut sorted = masks.clone();
        sorted.sort_unstable();
        assert_eq!(masks, sorted);
        // Determinism: recomputing yields the same diagnostic.
        assert_eq!(select_configuration(&field, &params), diag);
        // Benefits consistency: active channels match M_cur.
        for benefit in &benefits {
            let active = m_cur.contains(benefit.channel);
            assert_eq!(benefit.active, active);
            assert_eq!(benefit.a_milli.is_some(), active);
            assert_eq!(benefit.exceeds_lambda.is_some(), active);
        }
        // A2 agreement whenever every active A_m is outside lambda +/- 2^-15.
        // 2^-15 in Q32 units is 2^17 = 131072; scale by 1000 to stay integral.
        let lambda_scaled = u128::from(lambda) * (1u128 << 32);
        let threshold = 131_072u128 * 1000;
        let away = benefits.iter().filter(|b| b.active).all(|b| {
            let a = u128::from(b.a_q32.expect("active a_q32"));
            let scaled = a * 1000;
            scaled.abs_diff(lambda_scaled) > threshold
        });
        if away {
            a2_checked += 1;
            assert_eq!(best, a2_best, "A1 and A2 must agree away from lambda");
        }
    }
    assert!(
        computed_cases > 100,
        "property test covered too few scopes: {computed_cases}"
    );
    assert!(
        a2_checked > 20,
        "A2 agreement checked too few scopes: {a2_checked}"
    );
}

// --------------------------------------------------------------------------- D(A)

#[test]
fn eval_da_bounds_errors_and_out_of_range() {
    let boundaries = [
        MetricBoundary {
            metric: EvalMetric::Ilt,
            best: 8.4,
            boundary: 14.2,
        },
        MetricBoundary {
            metric: EvalMetric::Irs,
            best: 12.1,
            boundary: 23.7,
        },
        MetricBoundary {
            metric: EvalMetric::Fasr,
            best: 0.84,
            boundary: 0.62,
        },
        MetricBoundary {
            metric: EvalMetric::Sci,
            best: 0.79,
            boundary: 0.58,
        },
        MetricBoundary {
            metric: EvalMetric::Mre,
            best: 0.71,
            boundary: 0.53,
        },
    ];
    let config = EvalConfig::equal_weights(boundaries).expect("config");
    assert_eq!(config.weights(), &[0.2; 5]);
    assert_eq!(
        EvalMetric::ALL.map(EvalMetric::name),
        ["ilt", "irs", "fasr", "sci", "mre"]
    );
    let at_best = TaskMetrics {
        ilt: 8.4,
        irs: 12.1,
        fasr: 0.84,
        sci: 0.79,
        mre: 0.71,
        nasa_tlx: Some(42.1),
    };
    let r = evaluate_da(&config, &at_best).expect("eval");
    assert_eq!(r.d, 0.0);
    assert!(!r.out_of_range);
    assert!(
        r.terms
            .iter()
            .all(|t| t.deviation == 0.0 && !t.out_of_range)
    );
    let at_boundary = TaskMetrics {
        ilt: 14.2,
        irs: 23.7,
        fasr: 0.62,
        sci: 0.58,
        mre: 0.53,
        nasa_tlx: None,
    };
    let r = evaluate_da(&config, &at_boundary).expect("eval");
    assert!((r.d - 1.0).abs() < 1e-12);
    assert!(!r.out_of_range);
    let one_boundary = TaskMetrics {
        ilt: 14.2,
        ..at_best
    };
    let r = evaluate_da(&config, &one_boundary).expect("eval");
    assert!((r.d - 0.2f64.sqrt()).abs() < 1e-12);
    assert!(!r.out_of_range);
    let worse = TaskMetrics {
        ilt: 30.0,
        ..at_best
    };
    let r = evaluate_da(&config, &worse).expect("eval");
    assert!(r.d > 1.0);
    assert!(r.out_of_range);
    assert!((r.terms[0].deviation - (30.0 - 8.4) / (14.2 - 8.4)).abs() < 1e-12);
    // No silent clipping: a value better than best is flagged out of range too.
    let better = TaskMetrics {
        fasr: 0.95,
        ..at_best
    };
    let r = evaluate_da(&config, &better).expect("eval");
    assert!(r.out_of_range);
    assert!(r.terms[2].deviation < 0.0);
    // NASA-TLX is reported separately and does not enter D(A).
    let with_tlx = TaskMetrics {
        nasa_tlx: Some(95.0),
        ..at_best
    };
    assert_eq!(evaluate_da(&config, &with_tlx).expect("eval").d, 0.0);
    // Custom weights.
    let heavy = EvalConfig::with_weights(boundaries, [1.0, 0.0, 0.0, 0.0, 0.0]).expect("config");
    let r = evaluate_da(&heavy, &one_boundary).expect("eval");
    assert!((r.d - 1.0).abs() < 1e-12);
    // Validation errors.
    let bad_boundary = [
        boundaries[0],
        boundaries[1],
        boundaries[2],
        boundaries[3],
        boundaries[4],
    ];
    assert!(matches!(
        EvalConfig::with_weights(
            [
                MetricBoundary {
                    metric: EvalMetric::Ilt,
                    best: 1.0,
                    boundary: 1.0
                },
                boundaries[1],
                boundaries[2],
                boundaries[3],
                boundaries[4],
            ],
            [0.2; 5]
        ),
        Err(EvalError::DegenerateBoundary)
    ));
    assert!(matches!(
        EvalConfig::with_weights(
            [
                MetricBoundary {
                    metric: EvalMetric::Ilt,
                    best: f64::NAN,
                    boundary: 1.0
                },
                boundaries[1],
                boundaries[2],
                boundaries[3],
                boundaries[4],
            ],
            [0.2; 5]
        ),
        Err(EvalError::NonFinite)
    ));
    assert!(matches!(
        EvalConfig::with_weights(bad_boundary, [-0.2, 0.3, 0.3, 0.3, 0.3]),
        Err(EvalError::NegativeWeight | EvalError::BadWeightSum)
    ));
    assert!(matches!(
        EvalConfig::with_weights(boundaries, [0.5; 5]),
        Err(EvalError::BadWeightSum)
    ));
    let bad_metric = TaskMetrics {
        ilt: f64::INFINITY,
        ..at_best
    };
    assert!(matches!(
        evaluate_da(&config, &bad_metric),
        Err(EvalError::NonFinite)
    ));
    assert_eq!(
        EvalError::NonFinite.to_string(),
        "non-finite value in evaluation config or metrics"
    );
}

// --------------------------------------------------------------------------- export / explain

#[test]
fn jsonl_golden_deterministic_and_text_free() {
    let nodes = vec![
        node(SemRole::Paragraph, 1, 0, 0),
        node(SemRole::Group, 0, 0, 0),
        node(SemRole::Figure, 0, 0, 0),
    ];
    let mut graph = snapshot(nodes, &[(1, 0, EdgeKind::Child), (1, 2, EdgeKind::Child)]);
    graph.revision = 7;
    graph.epoch = Epoch(3);
    let params = FieldParams::v1();
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    let jsonl = to_jsonl(&field);
    let expected = concat!(
        "{\"kind\":\"field\",\"schema\":\"gorca.field.v1\",\"scope\":{\"kind\":\"desktop\"},\"revision\":7,\"epoch\":3,\"truncated\":false,\"params\":{\"field_version\":\"field.v1\",\"requirement_table\":\"req.v1\",\"weight_table\":\"wt.v1\",\"theta_q16\":32768,\"lambda_milli\":150,\"max_hops\":2,\"max_nodes\":50000,\"include_geometry\":true,\"max_scalars\":4096,\"rrf_k\":60,\"rrf_weights_milli\":[1000,500,250]},\"channels\":\"speech\",\"availability\":[1000,0,0],\"context\":[1000,1000,1000]}\n",
        "{\"kind\":\"node\",\"i\":0,\"role\":49,\"depth\":0,\"redacted\":false,\"req\":[1000,100,0],\"phi\":59577,\"status\":\"covered\",\"class\":\"text_content\",\"alt\":null}\n",
        "{\"kind\":\"node\",\"i\":1,\"role\":27,\"depth\":0,\"redacted\":false,\"req\":[0,0,0],\"phi\":0,\"status\":\"excluded_structural\",\"class\":\"none\",\"alt\":null}\n",
        "{\"kind\":\"node\",\"i\":2,\"role\":23,\"depth\":0,\"redacted\":false,\"req\":[0,0,1000],\"phi\":0,\"status\":\"uncovered\",\"class\":\"figure_undescribed\",\"alt\":null}\n",
        "{\"kind\":\"edge\",\"from\":1,\"to\":0,\"edge\":\"child\",\"weight\":900,\"psi\":53619}\n",
        "{\"kind\":\"edge\",\"from\":1,\"to\":2,\"edge\":\"child\",\"weight\":900,\"psi\":0}\n",
    );
    assert_eq!(String::from_utf8(jsonl.clone()).unwrap(), expected);
    // Byte-equal on a second build from an equal snapshot.
    let graph2 = snapshot(
        vec![
            node(SemRole::Paragraph, 1, 0, 0),
            node(SemRole::Group, 0, 0, 0),
            node(SemRole::Figure, 0, 0, 0),
        ],
        &[(1, 0, EdgeKind::Child), (1, 2, EdgeKind::Child)],
    );
    let mut graph2 = graph2;
    graph2.revision = 7;
    graph2.epoch = Epoch(3);
    let field2 = build_field(&graph2, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(to_jsonl(&field2), jsonl);
    // No raw text, lengths, hashes or stable paths in the export.
    let text = String::from_utf8(jsonl).unwrap();
    for forbidden in [
        "name_len",
        "desc_len",
        "text_len",
        "name_hash",
        "desc_hash",
        "stable_hash",
        "stable_path",
    ] {
        assert!(
            !text.contains(forbidden),
            "export must not contain {forbidden}"
        );
    }
    for line in text.lines() {
        let parsed: serde_json::Value = serde_json::from_str(line).expect("valid json line");
        assert!(!parsed["kind"].as_str().unwrap().is_empty());
    }
}

#[test]
fn jsonl_alternative_scope_and_redacted_serialization() {
    // Partial node with a covered alternative; scope Surface and Document variants.
    let nodes = vec![math_partial_node(), paragraph_covered_node()];
    let mut graph = snapshot(nodes, &[(0, 1, EdgeKind::DescribedBy)]);
    let params = FieldParams::v1();
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    let jsonl = String::from_utf8(to_jsonl(&field)).unwrap();
    assert!(jsonl.contains("\"alt\":{\"target\":1,\"hops\":1,\"kind\":\"described_by\"}"));
    // Surface scope.
    let key = NodeKey {
        app: AppId {
            connector: ConnectorId(2),
            serial: 5,
        },
        local: LocalId(9),
    };
    let mut surface = graph.clone();
    surface.scope = GraphScope::Surface(key);
    let field = build_field(&surface, avail(1000, 0, 0), ctx_one(), &params);
    let line = String::from_utf8(to_jsonl(&field)).unwrap();
    assert!(line.starts_with(
        "{\"kind\":\"field\",\"schema\":\"gorca.field.v1\",\"scope\":{\"kind\":\"surface\",\"connector\":2,\"serial\":5,\"local\":9}"
    ));
    // Document scope.
    graph.scope = GraphScope::Document(DocId(4));
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    let line = String::from_utf8(to_jsonl(&field)).unwrap();
    assert!(line.starts_with(
        "{\"kind\":\"field\",\"schema\":\"gorca.field.v1\",\"scope\":{\"kind\":\"document\",\"id\":4}"
    ));
    // Empty channels string when no output channel is active.
    let field = build_field(&graph, avail(0, 0, 0), ctx_one(), &params);
    let line = String::from_utf8(to_jsonl(&field)).unwrap();
    assert!(line.contains("\"channels\":\"\""));
    // Redacted node identity serialisation.
    let redacted_nodes = vec![
        node_raw(SemRole::TextBox as u16, flags_known(), true, 0, 0, 0),
        paragraph_covered_node(),
    ];
    let graph = snapshot(redacted_nodes, &[(0, 1, EdgeKind::DescribedBy)]);
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    let line = String::from_utf8(to_jsonl(&field)).unwrap();
    assert!(line.contains(
        "{\"kind\":\"node\",\"i\":0,\"role\":70,\"depth\":0,\"redacted\":true,\"req\":[0,0,0],\"phi\":0,\"status\":\"redacted\",\"class\":\"none\",\"alt\":null}"
    ));
    assert!(line.contains(
        "{\"kind\":\"edge\",\"from\":0,\"to\":1,\"edge\":\"described_by\",\"weight\":0,\"psi\":0}"
    ));
}

#[test]
fn explain_structs_expose_scope_and_node_diagnostics() {
    let nodes = vec![
        math_partial_node(),
        paragraph_covered_node(),
        node_raw(SemRole::Paragraph as u16, 0, false, 1, 0, 0),
    ];
    let graph = snapshot(nodes, &[(0, 1, EdgeKind::DescribedBy)]);
    let params = FieldParams::v1();
    let field = build_field(&graph, avail(1000, 0, 0), ctx_one(), &params);
    let ex = explain(&field, &params);
    assert_eq!(ex.schema, FIELD_SCHEMA);
    assert_eq!(ex.scope, GraphScope::Desktop);
    assert_eq!(ex.revision, 1);
    assert_eq!(ex.epoch, Epoch(1));
    assert!(!ex.truncated);
    assert_eq!(ex.node_count, 3);
    assert_eq!(ex.edge_count, 1);
    assert_eq!(ex.channels_mask, 1);
    assert_eq!(
        ex.counts_by_status[CoverageStatus::Partial.code() as usize],
        1
    );
    assert_eq!(
        ex.counts_by_status[CoverageStatus::Covered.code() as usize],
        1
    );
    assert_eq!(
        ex.counts_by_status[CoverageStatus::Unknown.code() as usize],
        1
    );
    assert_eq!(ex.counts_by_class[ReqClass::Math.code() as usize], 1);
    assert_eq!(
        ex.configuration.best(),
        Some(ChannelMask::single(Channel::Speech))
    );
    let n0 = explain_node(&field, 0).expect("node 0");
    assert_eq!(n0.index, 0);
    assert_eq!(n0.role, SemRole::Math as u16);
    assert_eq!(n0.depth, 0);
    assert!(!n0.redacted);
    assert_eq!(n0.req, [500, 800, 200]);
    assert_eq!(n0.phi, 21845);
    assert_eq!(n0.status, CoverageStatus::Partial);
    assert_eq!(n0.class, ReqClass::Math);
    assert_eq!(
        n0.alternative,
        Some(Alternative {
            target: 1,
            hops: 1,
            kind: EdgeKind::DescribedBy
        })
    );
    let n2 = explain_node(&field, 2).expect("node 2");
    assert_eq!(n2.status, CoverageStatus::Unknown);
    assert_eq!(n2.class, ReqClass::None);
    assert_eq!(n2.req, [0, 0, 0]);
    assert_eq!(n2.alternative, None);
    assert_eq!(explain_node(&field, 3), None);
}

// --------------------------------------------------------------------------- BigNat + properties

#[test]
fn bignat_arithmetic_matches_exact_identities() {
    let max = BigNat::from_u64(u64::MAX);
    let two = BigNat::from_u64(2);
    let three = max.mul_small(3);
    let expected_floor = (u128::from(u64::MAX) * 3 / 7) as u64;
    assert_eq!(three.div_floor_u64(&BigNat::from_u64(7)), expected_floor);
    let expected_round = ((2u128 * u128::from(u64::MAX) * 3 + 7) / 14) as u64;
    assert_eq!(
        three.round_half_up_div_u64(&BigNat::from_u64(7)),
        expected_round
    );
    // (2^64)^2 identity: (a+1)^2 == a^2 + 2a + 1.
    let mut plus_one = max.clone();
    plus_one.add_assign(&BigNat::from_u64(1));
    let square_plus = plus_one.mul(&plus_one);
    let mut lhs = max.mul(&max);
    let mut mid = max.mul_small(2);
    mid.add_assign(&BigNat::from_u64(1));
    lhs.add_assign(&mid);
    assert_eq!(square_plus, lhs);
    // Multiplication by a small factor equals repeated addition.
    let a = BigNat::from_u64(123_456_789_012_345_678);
    let mut repeated = BigNat::default();
    for _ in 0..7 {
        repeated.add_assign(&a);
    }
    assert_eq!(a.mul_small(7), repeated);
    // Division edge cases.
    assert_eq!(BigNat::from_u64(5).div_floor_u64(&BigNat::from_u64(10)), 0);
    assert_eq!(BigNat::from_u64(5).div_floor_u64(&BigNat::from_u64(0)), 0);
    assert_eq!(BigNat::from_u64(0).round_half_up_div_u64(&two), 0);
    assert_eq!(
        BigNat::from_u64(10).round_half_up_div_u64(&BigNat::from_u64(3)),
        3
    );
    assert_eq!(
        BigNat::from_u64(11).round_half_up_div_u64(&BigNat::from_u64(3)),
        4
    );
}

#[test]
fn build_field_is_deterministic_across_repeated_calls() {
    let nodes = vec![
        math_partial_node(),
        paragraph_covered_node(),
        node(SemRole::Group, 0, 0, 0),
        node(SemRole::Figure, 0, 0, 0),
    ];
    let edges = [
        (0, 2, EdgeKind::Child),
        (1, 2, EdgeKind::Child),
        (0, 1, EdgeKind::DescribedBy),
        (2, 3, EdgeKind::Child),
        (0, 0, EdgeKind::Child),
    ];
    let g1 = snapshot(nodes.clone(), &edges);
    let g2 = snapshot(nodes, &edges);
    let params = FieldParams::v1();
    let avail = avail(1000, 500, 0);
    let f1 = build_field(&g1, avail, ctx_one(), &params);
    let f2 = build_field(&g2, avail, ctx_one(), &params);
    assert_eq!(to_jsonl(&f1), to_jsonl(&f2));
    assert_eq!(f1.nodes.as_ref(), f2.nodes.as_ref());
    assert_eq!(f1.edge_targets.as_ref(), f2.edge_targets.as_ref());
    assert_eq!(f1.edge_psi.as_ref(), f2.edge_psi.as_ref());
    assert_eq!(f1.summary, f2.summary);
    assert_eq!(
        select_configuration(&f1, &params),
        select_configuration(&f2, &params)
    );
    assert_eq!(explain(&f1, &params), explain(&f2, &params));
    // Repeated build from the same snapshot is byte-equal too.
    let f3 = build_field(&g1, avail, ctx_one(), &params);
    assert_eq!(to_jsonl(&f1), to_jsonl(&f3));
}

#[test]
fn seams_accept_real_gv_snapshot_from_provider() {
    struct MiniNode {
        role: SemRole,
        name: &'static str,
        desc: &'static str,
        children: Vec<usize>,
        parent: Option<usize>,
    }
    struct Mini(Vec<MiniNode>);
    impl NodeProvider for Mini {
        type Id = usize;
        fn root(&self) -> Option<usize> {
            Some(0)
        }
        fn children(&self, id: usize, f: &mut dyn FnMut(usize)) {
            for &c in &self.0[id].children {
                f(c);
            }
        }
        fn child_count(&self, id: usize) -> u16 {
            self.0[id].children.len() as u16
        }
        fn parent(&self, id: usize) -> Option<usize> {
            self.0[id].parent
        }
        fn sibling_index(&self, _id: usize) -> u16 {
            0
        }
        fn with_info(&self, id: usize, f: &mut dyn FnMut(&NodeInfo<'_>)) -> bool {
            let n = &self.0[id];
            f(&NodeInfo {
                role: n.role as u16,
                sem_flags: 0,
                struct_flags: 0,
                struct_known: true,
                name: Some(n.name),
                description: Some(n.desc),
                text: None,
                bounds: None,
                sem_rev: 0,
                secret: false,
            });
            true
        }
        fn relations(&self, _id: usize, _f: &mut dyn FnMut(EdgeKind, usize)) {}
        fn app(&self) -> AppStableId {
            AppStableId::from_name("org.example.Mini")
        }
        fn toolkit(&self) -> u8 {
            TOOLKIT_GTK
        }
        fn revision(&self) -> u64 {
            9
        }
    }
    let mini = Mini(vec![
        MiniNode {
            role: SemRole::Window,
            name: "W",
            desc: "",
            children: vec![1, 2, 3],
            parent: None,
        },
        MiniNode {
            role: SemRole::Paragraph,
            name: "Hello",
            desc: "",
            children: Vec::new(),
            parent: Some(0),
        },
        MiniNode {
            role: SemRole::Figure,
            name: "",
            desc: "",
            children: Vec::new(),
            parent: Some(0),
        },
        MiniNode {
            role: SemRole::Figure,
            name: "",
            desc: "A described figure",
            children: Vec::new(),
            parent: Some(0),
        },
    ]);
    let keys = GraphKeys::from_parts([7u8; 16], [9u8; 16]);
    let gv = build_snapshot(
        &mini,
        GraphScope::Desktop,
        GraphLimits::default(),
        keys,
        Epoch(4),
    );
    assert_eq!(gv.node_count(), 4);
    let params = FieldParams::v1();
    let field = build_field(&gv, avail(1000, 0, 0), ctx_one(), &params);
    assert_eq!(field.meta.revision, 9);
    assert_eq!(field.meta.epoch, Epoch(4));
    // Window structural, paragraph covered, undescribed figure uncovered, described covered.
    assert_eq!(
        field.node(0).unwrap().status_enum(),
        Some(CoverageStatus::ExcludedStructural)
    );
    assert_eq!(
        field.node(1).unwrap().status_enum(),
        Some(CoverageStatus::Covered)
    );
    assert_eq!(
        field.node(2).unwrap().status_enum(),
        Some(CoverageStatus::Uncovered)
    );
    assert_eq!(
        field.node(3).unwrap().status_enum(),
        Some(CoverageStatus::Covered)
    );
    assert_eq!(
        field.node(2).unwrap().class_enum(),
        Some(ReqClass::FigureUndescribed)
    );
    assert_eq!(
        field.node(3).unwrap().class_enum(),
        Some(ReqClass::FigureDescribed)
    );
    assert_eq!(&*field.summary.covered, &[1, 3]);
    assert_eq!(&*field.summary.uncovered, &[2]);
    // Incoming edges to the covered paragraph (Child from the window plus the builder's
    // FlowNext chain) carry positive psi; edges to the uncovered figure carry psi = 0.
    let incoming_paragraph: Vec<(u32, u32)> = field.incoming(1).collect();
    assert!(incoming_paragraph.iter().any(|&(src, e)| {
        src == 0
            && field.edge_kinds[e as usize] == EdgeKind::Child
            && field.edge_psi[e as usize] > 0
    }));
    assert!(
        incoming_paragraph
            .iter()
            .all(|&(_, e)| field.edge_psi[e as usize] > 0)
    );
    let incoming_figure: Vec<(u32, u32)> = field.incoming(2).collect();
    assert!(
        incoming_figure
            .iter()
            .any(|&(src, e)| { src == 0 && field.edge_kinds[e as usize] == EdgeKind::Child })
    );
    assert!(
        incoming_figure
            .iter()
            .all(|&(_, e)| field.edge_psi[e as usize] == 0)
    );
}

#[test]
fn hard_limits_and_param_sanitization() {
    let params = FieldParams::v1();
    assert_eq!(params.theta, Frac16(32768));
    assert_eq!(params.lambda, Milli(150));
    assert_eq!(params.max_hops, 2);
    assert_eq!(params.max_nodes, 50_000);
    assert!(params.include_geometry);
    assert_eq!(params.max_scalars, 4096);
    assert_eq!(params.rrf_k, 60);
    assert_eq!(params.rrf_weights_milli, [1000, 500, 250]);
    let meta = FieldParamsMeta::new(&params);
    assert_eq!(meta.field_version, "field.v1");
    assert_eq!(meta.requirement_table, "req.v1");
    assert_eq!(meta.weight_table, "wt.v1");
    assert_eq!(MAX_SUBSETS, 7);
    assert_eq!(MAX_ALT_HOPS, 2);
    assert_eq!(CHANNEL_COUNT, 3);
    assert_eq!(MILLI, 1000);
    assert_eq!(ONE16, 65535);
    let hostile = FieldParams {
        theta: Frac16(65535),
        lambda: Milli(2222),
        max_hops: 99,
        max_nodes: 10,
        include_geometry: false,
        max_scalars: 999_999,
        rrf_k: 0,
        rrf_weights_milli: [1, 2, 3],
    }
    .sanitized();
    assert_eq!(hostile.lambda, Milli(1000));
    assert_eq!(hostile.max_hops, 2);
    assert_eq!(hostile.max_scalars, 4096);
    assert_eq!(hostile.theta, Frac16(65535));
    assert_eq!(hostile.max_nodes, 10);
    assert!(!hostile.include_geometry);
    assert_eq!(hostile.rrf_k, 0);
    assert_eq!(hostile.rrf_weights_milli, [1, 2, 3]);
    // Milli helper clamping and channel masks.
    assert_eq!(Milli::from_per_mille(5000), Milli::ONE);
    assert_eq!(Milli(5000).clamped_value(), 1000);
    let mask = ChannelMask::from_bits(0xff);
    assert_eq!(mask.bits(), 0b111);
    assert_eq!(mask.count(), 3);
    assert!(mask.contains(Channel::Layout));
    let only_braille = ChannelMask::single(Channel::Braille);
    assert_eq!(only_braille.bits(), 2);
    assert_eq!(
        only_braille.iter().collect::<Vec<_>>(),
        vec![Channel::Braille]
    );
    assert_eq!(Channel::from_index(3), None);
    assert_eq!(Channel::from_index(0), Some(Channel::Speech));
    for channel in Channel::ALL {
        assert_eq!(Channel::from_index(channel.index() as u8), Some(channel));
        assert!(!channel.name().is_empty());
        assert_eq!(ChannelMask::single(channel).count(), 1);
    }
    assert_eq!(
        active_mask(&avail(0, 1, 0)),
        ChannelMask::single(Channel::Braille)
    );
    assert_eq!(active_mask(&avail(0, 0, 0)), ChannelMask::EMPTY);
    let _: Availability = avail(1000, 0, 0);
    let _: Context = ctx_one();
    let _ = [ReqClass::ALL.len(), REQ_CLASS_COUNT];
}
