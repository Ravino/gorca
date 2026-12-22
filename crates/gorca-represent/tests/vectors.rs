// SPDX-License-Identifier: GPL-3.0-or-later
//! Golden-vector verification against the exact-arithmetic Python reference
//! (`tools/research/representation/reference.py` -> `vectors.json`), ADR-0036 §3.11.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_lossless
)]

use std::path::Path;
use std::sync::Arc;

use gorca_graph::types::EdgeKind;
use gorca_graph::{GraphScope, NodeFeatures};
use gorca_model::Epoch;
use gorca_represent::{
    ChannelBenefit, ChannelMask, ConfigDiag, CoverageStatus, EvalConfig, EvalMetric, FieldMeta,
    FieldParams, FieldParamsMeta, FieldSnapshot, FieldSummary, Frac16, Milli, NodeField,
    NodeIdentity, REQ_CLASS_COUNT, ReqClass, RequirementDecision, RequirementTable, STATUS_COUNT,
    TaskMetrics, WeightTable, active_mask, edge_kind_from_ordinal, evaluate_da, phi, psi,
    select_configuration,
};
use serde_json::Value;

fn load_vectors() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/research/representation/vectors.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    serde_json::from_str(&text).expect("valid vectors.json")
}

fn u16_array(v: &Value) -> [u16; 3] {
    let arr = v.as_array().expect("array");
    assert_eq!(arr.len(), 3);
    [
        arr[0].as_u64().unwrap() as u16,
        arr[1].as_u64().unwrap() as u16,
        arr[2].as_u64().unwrap() as u16,
    ]
}

fn milli_array(v: &Value) -> [Milli; 3] {
    u16_array(v).map(Milli)
}

fn round_half_up(num: u128, den: u128) -> u128 {
    if den == 0 {
        0
    } else {
        (num * 2 + den) / (den * 2)
    }
}

/// Test-only reference of the printed (defective) thesis Eq. (4), normalising over M only.
fn printed_eq4(r: [Milli; 3], u: [Milli; 3], k: [Milli; 3], mask: u8) -> u16 {
    let mut numer: u128 = 0;
    let mut denom: u128 = 0;
    for i in 0..3 {
        if mask & (1 << i) != 0 {
            let ri = u128::from(r[i].clamped_value());
            denom += ri;
            numer += ri * u128::from(u[i].clamped_value()) * u128::from(k[i].clamped_value());
        }
    }
    if denom == 0 {
        return 0;
    }
    let q = round_half_up(numer * 65535, denom * 1_000_000);
    q.min(65535) as u16
}

fn synthetic_field(
    reqs: &[[u16; 3]],
    availability: [u16; 3],
    context: [u16; 3],
    theta: u16,
    lambda_milli: u16,
) -> FieldSnapshot {
    let avail = availability.map(Milli::from_per_mille);
    let ctx = context.map(Milli::from_per_mille);
    let m_cur = active_mask(&avail);
    let theta = Frac16(theta);
    let mut nodes = Vec::new();
    let mut identities = Vec::new();
    let mut counts_by_status = [0u32; STATUS_COUNT];
    let mut counts_by_class = [0u32; REQ_CLASS_COUNT];
    let mut covered = Vec::new();
    let mut partial = Vec::new();
    let mut uncovered = Vec::new();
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
            let coverage = phi(&r, &avail, &ctx, m_cur);
            let status = if coverage.0 >= theta.0 {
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
            _ => {}
        }
        nodes.push(NodeField {
            req: r.map(Milli::clamped_value),
            phi: coverage.0,
            alt_target: u32::MAX,
            status: status.code(),
            class: class.code(),
            alt_hops: 0,
            alt_kind: 0,
        });
        identities.push(NodeIdentity {
            role: 49,
            depth: 0,
            redacted: false,
        });
    }
    let params = FieldParams {
        theta,
        lambda: Milli(lambda_milli),
        ..FieldParams::v1()
    };
    let empty_u32: Arc<[u32]> = Arc::from(Vec::<u32>::new());
    let empty_u16: Arc<[u16]> = Arc::from(Vec::<u16>::new());
    FieldSnapshot {
        meta: FieldMeta {
            schema: "gorca.field.v1",
            scope: GraphScope::Desktop,
            revision: 1,
            epoch: Epoch(1),
            truncated: false,
            params: FieldParamsMeta::new(&params),
            channels_mask: m_cur.bits(),
            availability: availability
                .map(Milli::from_per_mille)
                .map(Milli::clamped_value),
            context: context.map(Milli::from_per_mille).map(Milli::clamped_value),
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
            unknown: Arc::from(Vec::<u32>::new()),
            covered: covered.into(),
        },
    }
}

#[test]
fn phi_goldens_match_python_reference() {
    let vectors = load_vectors();
    for case in vectors["phi"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let r = milli_array(&case["r"]);
        let u = milli_array(&case["u"]);
        let k = milli_array(&case["k"]);
        let mask = ChannelMask::from_bits(case["mask"].as_u64().unwrap() as u8);
        let expected = case["q16"].as_u64().unwrap() as u16;
        assert_eq!(phi(&r, &u, &k, mask), Frac16(expected), "phi golden {name}");
    }
}

#[test]
fn printed_eq4_negative_values_are_frozen() {
    let vectors = load_vectors();
    for case in vectors["printed_eq4"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let r = milli_array(&case["r"]);
        let u = milli_array(&case["u"]);
        let k = milli_array(&case["k"]);
        let mask = case["mask"].as_u64().unwrap() as u8;
        let expected = case["q16"].as_u64().unwrap() as u16;
        assert_eq!(printed_eq4(r, u, k, mask), expected, "printed Eq4 {name}");
        // Production phi must never match the printed defect where the two differ.
        let fixed = phi(&r, &u, &k, ChannelMask::from_bits(mask)).0;
        match name {
            "printed_blind_speech" => assert_eq!(fixed, 9830),
            "printed_blind_braille" => assert_eq!(fixed, 22937),
            "printed_blind_speech_braille" | "printed_blind_all" => assert_eq!(fixed, 32768),
            "printed_nonmonotone_layout" | "printed_nonmonotone_layout_speech" => {
                assert_eq!(fixed, 32768);
            }
            _ => {}
        }
    }
}

#[test]
fn psi_and_weight_goldens_match_python_reference() {
    let vectors = load_vectors();
    for case in vectors["psi"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let ci = Frac16(case["ci"].as_u64().unwrap() as u16);
        let cj = Frac16(case["cj"].as_u64().unwrap() as u16);
        let weight = Milli(case["weight"].as_u64().unwrap() as u16);
        let expected = case["q16"].as_u64().unwrap() as u16;
        assert_eq!(psi(ci, cj, weight), Frac16(expected), "psi golden {name}");
    }
    let table = WeightTable::v1();
    for row in vectors["weights"].as_array().unwrap() {
        let kind_ord = row["kind"].as_u64().unwrap() as u8;
        let kind = edge_kind_from_ordinal(kind_ord).expect("valid kind");
        let w_row = table.row(kind).expect("row");
        assert_eq!(w_row.prior.0 as u64, row["prior"].as_u64().unwrap());
        assert_eq!(w_row.tier as u64, row["tier"].as_u64().unwrap());
        assert_eq!(w_row.priority as u64, row["priority"].as_u64().unwrap());
        let c_struct = Milli(row["c_struct"].as_u64().unwrap() as u16);
        assert_eq!(
            table.weight_from_struct(kind, c_struct).0 as u64,
            row["weight"].as_u64().unwrap(),
            "weight {}",
            row["name"].as_str().unwrap()
        );
    }
}

#[test]
fn requirement_table_goldens_match_python_reference() {
    let vectors = load_vectors();
    let table = RequirementTable::v1();
    for case in vectors["tables"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let node = NodeFeatures {
            role: case["role"].as_u64().unwrap() as u16,
            flags: if case["struct_known"].as_bool().unwrap() {
                1 << 7
            } else {
                0
            },
            redacted: case["redacted"].as_bool().unwrap(),
            name_len: case["name_len"].as_u64().unwrap() as u16,
            desc_len: case["desc_len"].as_u64().unwrap() as u16,
            text_len: case["text_len"].as_u64().unwrap() as u32,
            ..NodeFeatures::default()
        };
        let decision = table.evaluate(&node);
        match case["decision"].as_str().unwrap() {
            "redacted" => assert_eq!(decision, RequirementDecision::Redacted, "{name}"),
            "unknown" => assert_eq!(decision, RequirementDecision::Unknown, "{name}"),
            "excluded" => assert_eq!(decision, RequirementDecision::Excluded, "{name}"),
            "scored" => match decision {
                RequirementDecision::Scored { class, req } => {
                    assert_eq!(
                        class.name(),
                        case["class"].as_str().unwrap(),
                        "class {name}"
                    );
                    assert_eq!(req, u16_array(&case["req"]), "req {name}");
                }
                other => panic!("{name}: expected scored, got {other:?}"),
            },
            other => panic!("unknown decision {other}"),
        }
    }
}

#[test]
fn config_goldens_match_python_reference() {
    let vectors = load_vectors();
    for case in vectors["configs"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let reqs: Vec<[u16; 3]> = case["reqs"]
            .as_array()
            .unwrap()
            .iter()
            .map(u16_array)
            .collect();
        let availability = u16_array(&case["availability"]);
        let context = u16_array(&case["context"]);
        let theta = case["theta"].as_u64().unwrap() as u16;
        let lambda = case["lambda_milli"].as_u64().unwrap() as u16;
        let field = synthetic_field(&reqs, availability, context, theta, lambda);
        let params = FieldParams {
            theta: Frac16(theta),
            lambda: Milli(lambda),
            ..FieldParams::v1()
        };
        let diag = select_configuration(&field, &params);
        match case["diag"].as_str().unwrap() {
            "no_channels" => {
                assert_eq!(diag, ConfigDiag::NoChannels, "{name}");
                continue;
            }
            "no_presentable" => {
                assert_eq!(diag, ConfigDiag::NoPresentable, "{name}");
                continue;
            }
            "computed" => {}
            other => panic!("unknown diag {other}"),
        }
        let ConfigDiag::Computed {
            best,
            a2_best,
            subsets,
            benefits,
        } = &diag
        else {
            panic!("{name}: expected computed, got {diag:?}");
        };
        assert_eq!(
            best.bits() as u64,
            case["best"].as_u64().unwrap(),
            "{name} best"
        );
        assert_eq!(
            a2_best.bits() as u64,
            case["a2_best"].as_u64().unwrap(),
            "{name} a2_best"
        );
        let expected_subsets = case["subsets"].as_array().unwrap();
        assert_eq!(subsets.len(), expected_subsets.len(), "{name} subset count");
        let mut raw_best_key: Option<(i64, i64, i64)> = None;
        let mut raw_best_mask: u8 = 0;
        for (got, exp) in subsets.iter().zip(expected_subsets) {
            assert_eq!(
                got.mask.bits() as u64,
                exp["mask"].as_u64().unwrap(),
                "{name} mask"
            );
            assert_eq!(
                got.channels as u64,
                exp["channels"].as_u64().unwrap(),
                "{name} ch"
            );
            assert_eq!(
                got.sum_phi_q16,
                exp["sum_phi_q16"].as_u64().unwrap(),
                "{name} sum_phi"
            );
            assert_eq!(
                got.mean_phi.0 as u64,
                exp["mean_phi"].as_u64().unwrap(),
                "{name} mean_phi"
            );
            assert_eq!(
                got.score,
                i128::from(exp["score"].as_i64().unwrap()),
                "{name} score"
            );
            let raw_score = exp["raw_score"].as_i64().unwrap();
            let key = (
                raw_score,
                -i64::from(got.channels),
                -i64::from(got.mask.bits()),
            );
            if raw_best_key.is_none_or(|cur| key > cur) {
                raw_best_key = Some(key);
                raw_best_mask = got.mask.bits();
            }
        }
        assert_eq!(
            raw_best_mask as u64,
            case["raw_best"].as_u64().unwrap(),
            "{name} raw_best"
        );
        let expected_benefits = case["benefits"].as_array().unwrap();
        assert_eq!(benefits.len(), 3);
        for (i, (got, exp)) in benefits.iter().zip(expected_benefits).enumerate() {
            let expected = ChannelBenefit {
                channel: gorca_represent::Channel::ALL[i],
                active: exp["active"].as_bool().unwrap(),
                a_milli: exp["a_milli"].as_u64().map(|v| v as u16),
                a_q32: exp["a_q32"].as_u64(),
                margin_milli: exp["margin_milli"].as_i64().map(|v| v as i16),
                exceeds_lambda: exp["exceeds_lambda"].as_bool(),
            };
            assert_eq!(*got, expected, "{name} benefit {i}");
        }
    }
}

#[test]
fn da_goldens_match_python_reference() {
    let vectors = load_vectors();
    for case in vectors["eval"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut boundaries = [gorca_represent::MetricBoundary {
            metric: EvalMetric::Ilt,
            best: 0.0,
            boundary: 1.0,
        }; 5];
        for (i, b) in case["boundaries"].as_array().unwrap().iter().enumerate() {
            let idx = b[0].as_u64().unwrap() as usize;
            boundaries[i] = gorca_represent::MetricBoundary {
                metric: EvalMetric::ALL[idx],
                best: b[1].as_f64().unwrap(),
                boundary: b[2].as_f64().unwrap(),
            };
        }
        let w = case["weights"].as_array().unwrap();
        let weights = [
            w[0].as_f64().unwrap(),
            w[1].as_f64().unwrap(),
            w[2].as_f64().unwrap(),
            w[3].as_f64().unwrap(),
            w[4].as_f64().unwrap(),
        ];
        let config = EvalConfig::with_weights(boundaries, weights).expect("valid eval config");
        let m = case["metrics"].as_array().unwrap();
        let metrics = TaskMetrics {
            ilt: m[0].as_f64().unwrap(),
            irs: m[1].as_f64().unwrap(),
            fasr: m[2].as_f64().unwrap(),
            sci: m[3].as_f64().unwrap(),
            mre: m[4].as_f64().unwrap(),
            nasa_tlx: None,
        };
        let result = evaluate_da(&config, &metrics).expect("eval");
        let expected_d = case["d"].as_f64().unwrap();
        assert!(
            (result.d - expected_d).abs() < 1e-12,
            "{name}: d {} vs {expected_d}",
            result.d
        );
        assert_eq!(
            result.out_of_range,
            case["out_of_range"].as_bool().unwrap(),
            "{name} out_of_range"
        );
        for (got, exp) in result.terms.iter().zip(case["terms"].as_array().unwrap()) {
            assert!(
                (got.deviation - exp["deviation"].as_f64().unwrap()).abs() < 1e-12,
                "{name} deviation"
            );
            assert_eq!(got.out_of_range, exp["out_of_range"].as_bool().unwrap());
        }
    }
}
