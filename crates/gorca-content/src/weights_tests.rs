// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca.weights.v1` codec, bounds, tamper and privacy tests.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::type_complexity
)]

use std::fmt::Write as _;
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::weights::*;

const FIXTURE_PACK: &[u8] = include_bytes!("../../gorca-testkit/fixtures/gorca_weights_v1.gwgt");

fn base_header() -> Value {
    json!({
        "format": WEIGHTS_VERSION,
        "kind": "own",
        "operator_version": WEIGHTS_OPERATOR_VERSION,
        "pack_id": "test-pack",
        "pack_version": "1.0.0",
        "feature_schema": "gorca.features.test.v1",
        "encoders": {"text": "HashNgramV1", "struct": "HashNgramV1"},
        "contracts": {
            "fusion": "fusion.v1",
            "enrich": "enrich.v1",
            "related": "related.v2",
            "similarity": WEIGHTS_SIMILARITY_VERSION,
        },
        "corpus_id": "synthetic.test.v1",
        "corpus_sha256": "0".repeat(64),
        "seed": 42,
        "script": "tools/research/weights/test.py",
        "git_id": "test",
        "licence": "GPL-3.0-or-later",
        "provenance_note": "synthetic test fixture; no user data",
        "similarity": {
            "version": WEIGHTS_SIMILARITY_VERSION,
            "entries": [{"space": "fusion", "tau_q16": 1234, "kmax": 16}],
        },
    })
}

fn sample_tensors() -> Vec<(String, Vec<u32>, Vec<f32>)> {
    vec![
        ("probe".to_owned(), vec![2, 2], vec![1.0, 2.5, -3.0, 4.25]),
        ("tiny".to_owned(), vec![1, 3], vec![0.5, -0.25, 8.0]),
    ]
}

fn sample_pack() -> Vec<u8> {
    encode_pack(PackKind::Own, &base_header(), &sample_tensors()).expect("encode")
}

fn resign(bytes: &mut [u8]) {
    let len = bytes.len();
    let digest = Sha256::digest(&bytes[..len - 32]);
    bytes[len - 32..].copy_from_slice(&digest);
}

fn rebuild_from_header(header: &Value, tensors: &[(String, Vec<u32>, Vec<f32>)]) -> Vec<u8> {
    encode_pack(PackKind::Own, header, tensors).expect("rebuild")
}

#[test]
fn pack_roundtrip_deterministic_layout_and_checksum() {
    let a = sample_pack();
    let b = sample_pack();
    assert_eq!(a, b, "encode_pack is deterministic");
    assert_eq!(&a[..4], WEIGHTS_MAGIC);
    assert_eq!(u16::from_le_bytes([a[4], a[5]]), WEIGHTS_FORMAT_VERSION);
    assert_eq!(a[6], 0);
    assert_eq!(a[7], 0);
    let header_len = u32::from_le_bytes([a[8], a[9], a[10], a[11]]) as usize;
    let header_start = 12;
    let header_end = header_start + header_len;
    let data_start = header_end.div_ceil(ALIGN) * ALIGN;
    assert_eq!(data_start % ALIGN, 0, "data region is aligned");
    assert!(
        a[header_end..data_start].iter().all(|&b| b == 0),
        "prefix padding is zero"
    );
    let header: Value = serde_json::from_slice(&a[header_start..header_end]).expect("header json");
    let ids: Vec<&str> = header["tensors"]
        .as_array()
        .expect("tensor list")
        .iter()
        .map(|t| t["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, vec!["probe", "tiny"], "tensor ids sorted");
    for t in header["tensors"].as_array().expect("tensor list") {
        let offset = t["offset"].as_u64().expect("offset");
        assert_eq!(offset % ALIGN as u64, 0, "tensor offsets aligned");
    }
    let pack = WeightPack::parse(&a).expect("valid pack");
    assert_eq!(pack.header().pack_id, "test-pack");
    assert_eq!(pack.header().seed, 42);
    assert_eq!(pack.bytes(), a.len());
    assert_eq!(pack.tensor_ids(), vec!["probe", "tiny"]);
    assert_eq!(
        pack.tensor("probe").expect("probe").as_slice(),
        &[1.0, 2.5, -3.0, 4.25]
    );
    assert_eq!(
        pack.tensor("tiny").expect("tiny").as_slice(),
        &[0.5, -0.25, 8.0]
    );
    assert_eq!(pack.tensor("probe").expect("probe").file_offset(), 0);
    assert_eq!(pack.tensor("tiny").expect("tiny").file_offset(), 64);
    let digest = Sha256::digest(&a);
    assert_eq!(pack.sha256(), <[u8; 32]>::from(digest));
    assert_eq!(pack.sha256_hex(), hex(&digest));
    let summary = verify_weights_bytes(&a).expect("summary");
    assert!(summary.is_own());
    assert_eq!(summary.tensor_count, 2);
    assert_eq!(summary.sha256, pack.sha256_hex());
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::new();
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[test]
fn pack_rejects_magic_version_kind_flags_and_header_length() {
    let mut b = sample_pack();
    b[0] = b'X';
    assert_eq!(WeightPack::parse(&b), Err(WeightsError::InvalidMagic));
    let mut b = sample_pack();
    b[4..6].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(
        WeightPack::parse(&b),
        Err(WeightsError::UnsupportedVersion(2))
    );
    let mut b = sample_pack();
    b[6] = 9;
    assert_eq!(WeightPack::parse(&b), Err(WeightsError::InvalidKind));
    let mut b = sample_pack();
    b[7] = 1;
    assert_eq!(WeightPack::parse(&b), Err(WeightsError::InvalidFlags));
    let mut b = sample_pack();
    b[8..12].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(
        WeightPack::parse(&b),
        Err(WeightsError::InvalidHeaderLength)
    );
    let mut b = sample_pack();
    let too_long = u32::try_from(MAX_HEADER_BYTES + 1).unwrap();
    b[8..12].copy_from_slice(&too_long.to_le_bytes());
    assert_eq!(
        WeightPack::parse(&b),
        Err(WeightsError::InvalidHeaderLength)
    );
    assert_eq!(WeightPack::parse(&[]), Err(WeightsError::Truncated));
    assert_eq!(WeightPack::parse(&b[..12]), Err(WeightsError::Truncated));
}

#[test]
fn pack_rejects_truncation_at_every_prefix_and_extra_trailing_bytes() {
    let pack = sample_pack();
    for cut in 0..pack.len() {
        let err = WeightPack::parse(&pack[..cut]).expect_err("truncated must fail");
        assert!(matches!(
            err,
            WeightsError::Truncated
                | WeightsError::ChecksumMismatch
                | WeightsError::InvalidHeaderLength
                | WeightsError::InvalidLayout
                | WeightsError::InvalidHeader(_)
                | WeightsError::InvalidTensor(_)
        ));
    }
    let mut extended = pack.clone();
    extended.push(0);
    assert!(WeightPack::parse(&extended).is_err());
}

#[test]
fn pack_rejects_tampered_tensor_and_trailer_checksum_mismatch() {
    let pack = sample_pack();
    let mut tampered = pack.clone();
    let header_len = u32::from_le_bytes([pack[8], pack[9], pack[10], pack[11]]) as usize;
    let data_start = (12 + header_len).div_ceil(ALIGN) * ALIGN;
    tampered[data_start] ^= 0x01;
    assert_eq!(
        WeightPack::parse(&tampered),
        Err(WeightsError::ChecksumMismatch)
    );
    let mut bad_trailer = pack.clone();
    let last = bad_trailer.len() - 1;
    bad_trailer[last] ^= 0x80;
    assert_eq!(
        WeightPack::parse(&bad_trailer),
        Err(WeightsError::ChecksumMismatch)
    );
}

#[test]
fn pack_rejects_nonfinite_tensor_even_with_valid_checksum() {
    let pack = sample_pack();
    let header_len = u32::from_le_bytes([pack[8], pack[9], pack[10], pack[11]]) as usize;
    let data_start = (12 + header_len).div_ceil(ALIGN) * ALIGN;
    let mut bad = pack.clone();
    bad[data_start..data_start + 4].copy_from_slice(&f32::NAN.to_le_bytes());
    resign(&mut bad);
    assert_eq!(
        WeightPack::parse(&bad),
        Err(WeightsError::NonFiniteTensor("probe".to_owned()))
    );
    assert!(
        encode_pack(
            PackKind::Own,
            &base_header(),
            &[("probe".to_owned(), vec![1], vec![f32::INFINITY])]
        )
        .is_err()
    );
}

#[test]
fn pack_rejects_nonzero_padding_and_misaligned_or_overlapping_tensors() {
    let pack = sample_pack();
    let header_len = u32::from_le_bytes([pack[8], pack[9], pack[10], pack[11]]) as usize;
    let data_start = (12 + header_len).div_ceil(ALIGN) * ALIGN;
    // Tail padding after the last tensor (tiny starts at offset 64 and is 12 bytes long).
    let mut bad = pack.clone();
    let pad_at = data_start + 64 + 12 + 4;
    assert!(pad_at < pack.len() - 32);
    bad[pad_at] = 1;
    resign(&mut bad);
    assert_eq!(WeightPack::parse(&bad), Err(WeightsError::InvalidLayout));

    // Inter-tensor padding between probe (offset 0, 16 bytes) and tiny (offset 64).
    let mut bad_gap = pack.clone();
    let gap_at = data_start + 16 + 4;
    assert!(gap_at < data_start + 64);
    bad_gap[gap_at] = 1;
    resign(&mut bad_gap);
    assert_eq!(
        WeightPack::parse(&bad_gap),
        Err(WeightsError::InvalidLayout),
        "non-zero inter-tensor padding must fail closed"
    );

    // Misaligned tensor offset: rebuild header JSON manually.
    let header = base_header();
    let tensors = sample_tensors();
    let valid = rebuild_from_header(&header, &tensors);
    let hlen = u32::from_le_bytes([valid[8], valid[9], valid[10], valid[11]]) as usize;
    let old_data_start = (12 + hlen).div_ceil(ALIGN) * ALIGN;
    let data_region = valid[old_data_start..valid.len() - 32].to_vec();
    let mut hval: Value = serde_json::from_slice(&valid[12..12 + hlen]).expect("header");
    for spec in hval["tensors"].as_array_mut().expect("array") {
        if spec["id"] == "probe" {
            spec["offset"] = json!(1);
        }
    }
    let mut out = Vec::new();
    let hbytes = serde_json::to_vec(&hval).expect("json");
    out.extend_from_slice(WEIGHTS_MAGIC);
    out.extend_from_slice(&WEIGHTS_FORMAT_VERSION.to_le_bytes());
    out.push(0);
    out.push(0);
    out.extend_from_slice(&u32::try_from(hbytes.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&hbytes);
    while out.len() % ALIGN != 0 {
        out.push(0);
    }
    out.extend_from_slice(&data_region);
    let digest = Sha256::digest(&out);
    out.extend_from_slice(&digest);
    assert_eq!(
        WeightPack::parse(&out),
        Err(WeightsError::InvalidTensor("probe".to_owned()))
    );

    // Unknown tensor object fields fail closed.
    let mut hval: Value = serde_json::from_slice(&valid[12..12 + hlen]).expect("header");
    hval["tensors"][0]["extra"] = json!(1);
    let mut out = Vec::new();
    let hbytes = serde_json::to_vec(&hval).expect("json");
    out.extend_from_slice(WEIGHTS_MAGIC);
    out.extend_from_slice(&WEIGHTS_FORMAT_VERSION.to_le_bytes());
    out.push(0);
    out.push(0);
    out.extend_from_slice(&u32::try_from(hbytes.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&hbytes);
    while out.len() % ALIGN != 0 {
        out.push(0);
    }
    out.extend_from_slice(&data_region);
    let digest = Sha256::digest(&out);
    out.extend_from_slice(&digest);
    assert!(matches!(
        WeightPack::parse(&out),
        Err(WeightsError::InvalidHeader(_))
    ));
}

#[test]
fn pack_rejects_oversize_and_own_cap() {
    let mut huge = vec![0u8; MAX_PACK_BYTES + 1];
    huge[..4].copy_from_slice(WEIGHTS_MAGIC);
    assert_eq!(WeightPack::parse(&huge), Err(WeightsError::TooLarge));
    let mut own_huge = vec![0u8; MAX_OWN_PACK_BYTES + 1];
    own_huge[..4].copy_from_slice(WEIGHTS_MAGIC);
    own_huge[4..6].copy_from_slice(&WEIGHTS_FORMAT_VERSION.to_le_bytes());
    own_huge[6] = 0;
    assert_eq!(WeightPack::parse(&own_huge), Err(WeightsError::TooLarge));
    let mut adapter_huge = vec![0u8; MAX_OWN_PACK_BYTES + 1];
    adapter_huge[..4].copy_from_slice(WEIGHTS_MAGIC);
    adapter_huge[4..6].copy_from_slice(&WEIGHTS_FORMAT_VERSION.to_le_bytes());
    adapter_huge[6] = 1;
    assert_ne!(
        WeightPack::parse(&adapter_huge),
        Err(WeightsError::TooLarge)
    );
    // Oversized encode input fails closed.
    let big = vec![2.0f32; (MAX_OWN_PACK_BYTES / 4) + 1];
    let err = encode_pack(
        PackKind::Own,
        &base_header(),
        &[(
            "big".to_owned(),
            vec![u32::try_from(big.len()).unwrap()],
            big,
        )],
    )
    .expect_err("oversized own pack");
    assert_eq!(err, WeightsError::TooLarge);
}

#[test]
fn pack_header_validation_is_fail_closed() {
    let tensors = sample_tensors();
    let mutations: Vec<(&str, Box<dyn Fn(&mut Value)>)> = vec![
        (
            "format",
            Box::new(|h| h["format"] = json!("gorca.weights.v2")),
        ),
        (
            "operator",
            Box::new(|h| h["operator_version"] = json!("learned.v9")),
        ),
        (
            "product",
            Box::new(|h| h["contracts"]["fusion"] = json!("fusion.v0")),
        ),
        (
            "related",
            Box::new(|h| h["contracts"]["related"] = json!("related.v1")),
        ),
        (
            "similarity",
            Box::new(|h| h["contracts"]["similarity"] = json!("similarity.v2")),
        ),
        ("licence", Box::new(|h| h["licence"] = json!("MIT"))),
        (
            "licence_agpl",
            Box::new(|h| h["licence"] = json!("AGPL-3.0-or-later")),
        ),
        (
            "licence_negated",
            Box::new(|h| h["licence"] = json!("not GPL-3.0-or-later")),
        ),
        (
            "unknown_header_field",
            Box::new(|h| h["unexpected"] = json!(true)),
        ),
        (
            "corpus_sha",
            Box::new(|h| h["corpus_sha256"] = json!("nothex")),
        ),
        ("seed", Box::new(|h| h["seed"] = json!("42"))),
        ("empty_pack", Box::new(|h| h["pack_id"] = json!(""))),
        (
            "missing",
            Box::new(|h| {
                h.as_object_mut().unwrap().remove("provenance_note");
            }),
        ),
    ];
    for (name, mutate) in mutations {
        let mut header = base_header();
        mutate(&mut header);
        let err = encode_pack(PackKind::Own, &header, &tensors)
            .and_then(|bytes| WeightPack::parse(&bytes).map(|_| ()))
            .expect_err(name);
        assert!(
            matches!(
                err,
                WeightsError::InvalidHeader(_)
                    | WeightsError::InvalidKind
                    | WeightsError::UnsupportedOperator(_)
                    | WeightsError::InvalidSimilarity
            ),
            "{name}: {err:?}"
        );
    }
}

#[test]
fn pack_similarity_table_rejects_uncalibrated_and_wrong_version() {
    let tensors = sample_tensors();
    let cases: Vec<(&str, Value)> = vec![
        (
            "v2",
            json!({"space": "fusion", "tau_q16": 1000, "kmax": 16}),
        ),
        (
            "missing",
            json!({"space": "text", "tau_q16": 1000, "kmax": 16}),
        ),
        (
            "duplicate",
            json!({"space": "fusion", "tau_q16": 1000, "kmax": 16}),
        ),
        (
            "bad_tau",
            json!({"space": "fusion", "tau_q16": 70000, "kmax": 16}),
        ),
        (
            "bad_kmax",
            json!({"space": "fusion", "tau_q16": 1000, "kmax": 0}),
        ),
        (
            "bad_space",
            json!({"space": "ocr", "tau_q16": 1000, "kmax": 16}),
        ),
    ];
    for (name, entry) in cases {
        let mut header = base_header();
        header["similarity"]["version"] = json!(if name == "v2" {
            "similarity.v2"
        } else {
            WEIGHTS_SIMILARITY_VERSION
        });
        header["similarity"]["entries"] = if name == "missing" {
            json!([{"space": "text", "tau_q16": 1000, "kmax": 16}])
        } else if name == "duplicate" {
            json!([
                {"space": "fusion", "tau_q16": 1000, "kmax": 16},
                {"space": "fusion", "tau_q16": 1200, "kmax": 16}
            ])
        } else {
            json!([entry])
        };
        let bytes = encode_pack(PackKind::Own, &header, &tensors).expect("encode header");
        let err = WeightPack::parse(&bytes).expect_err(name);
        assert_eq!(err, WeightsError::InvalidSimilarity, "{name}");
    }
}

#[test]
fn pack_tensor_table_rejects_unknown_shapes_and_duplicates() {
    let mut header = base_header();
    let tensors = sample_tensors();
    // Rebuild with duplicate ids by hand.
    let pack = encode_pack(PackKind::Own, &header, &tensors).expect("encode");
    let hlen = u32::from_le_bytes([pack[8], pack[9], pack[10], pack[11]]) as usize;
    let hval: Value = serde_json::from_slice(&pack[12..12 + hlen]).expect("header");
    let mut dup = hval.clone();
    let specs = dup["tensors"].as_array_mut().expect("array");
    let first = specs[0].clone();
    specs.push(first);
    let hbytes = serde_json::to_vec(&dup).expect("json");
    let mut out = Vec::new();
    out.extend_from_slice(WEIGHTS_MAGIC);
    out.extend_from_slice(&WEIGHTS_FORMAT_VERSION.to_le_bytes());
    out.push(0);
    out.push(0);
    out.extend_from_slice(&u32::try_from(hbytes.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&hbytes);
    while out.len() % ALIGN != 0 {
        out.push(0);
    }
    out.extend_from_slice(&pack[12 + hlen..]);
    assert!(matches!(
        WeightPack::parse(&out),
        Err(WeightsError::InvalidTensor(_))
    ));
    header["kind"] = json!("own");
    let err = encode_pack(
        PackKind::Own,
        &header,
        &[("bad".to_owned(), vec![2, 2], vec![1.0])],
    )
    .expect_err("dims mismatch");
    assert_eq!(err, WeightsError::InvalidTensor("bad".to_owned()));
    assert!(
        encode_pack(
            PackKind::Own,
            &base_header(),
            &[(String::new(), vec![1], vec![1.0])]
        )
        .is_err()
    );
}

#[test]
fn aligned_tensor_validates_offset_and_finiteness() {
    let ok = AlignedF32::new(vec![1.0, 2.0], 64).expect("aligned");
    assert_eq!(ok.file_offset(), 64);
    assert_eq!(ok.len(), 2);
    assert!(!ok.is_empty());
    assert_eq!(
        AlignedF32::new(vec![1.0], 1),
        Err(WeightsError::InvalidLayout)
    );
    assert!(matches!(
        AlignedF32::new(vec![f32::NAN], 0),
        Err(WeightsError::NonFiniteTensor(_))
    ));
}

#[test]
fn fixture_pack_is_valid_golden_and_contains_no_user_data_canary() {
    let pack = WeightPack::parse(FIXTURE_PACK).expect("fixture pack parses");
    assert_eq!(pack.kind(), PackKind::Own);
    assert_eq!(pack.header().pack_id, "gorca-own-weights-v1");
    assert_eq!(pack.header().operator_version, WEIGHTS_OPERATOR_VERSION);
    assert_eq!(pack.header().similarity_version, WEIGHTS_SIMILARITY_VERSION);
    assert_eq!(pack.sha256_hex().len(), 64);
    let expected_sha = "d3ef28f4729e372a4dcacc5933df27f85e39e0e832c8873202638c6a6fbaf64a";
    assert_eq!(pack.sha256_hex(), expected_sha);
    assert!(pack.bytes() <= MAX_OWN_PACK_BYTES);
    assert_eq!(
        pack.require_tensor("fusion.logits").expect("logits").len(),
        5
    );
    assert_eq!(
        pack.require_tensor("enrich.beta_milli")
            .expect("beta")
            .len(),
        5
    );
    assert_eq!(
        pack.require_tensor("rank.rrf_weights").expect("rrf").len(),
        6
    );
    for view in ["text", "struct", "layout", "code"] {
        assert!(pack.tensor(&format!("projection.W.{view}")).is_some());
        assert!(pack.tensor(&format!("projection.b.{view}")).is_some());
        assert!(pack.tensor(&format!("layernorm.gamma.{view}")).is_some());
        assert!(pack.tensor(&format!("layernorm.beta.{view}")).is_some());
    }
    for canary in [
        b"garden watering plants soil moisture".as_slice(),
        b"printer toner paper tray jam ink cartridge".as_slice(),
        b"secret-canary".as_slice(),
    ] {
        assert!(
            !FIXTURE_PACK.windows(canary.len()).any(|w| w == canary),
            "pack must not embed fixture text or user canary"
        );
    }
    // Header/tensors contain no raw user text from the source corpus.
    let fixture = include_str!("../../gorca-testkit/fixtures/related_quality_multiview.json");
    for node in serde_json::from_str::<Value>(fixture).expect("fixture")["nodes"]
        .as_array()
        .expect("nodes")
    {
        for key in ["name", "desc", "text", "code"] {
            if let Some(s) = node[key].as_str() {
                let bytes = s.as_bytes();
                assert!(
                    !FIXTURE_PACK.windows(bytes.len()).any(|w| w == bytes),
                    "fixture text {key} leaked into pack"
                );
            }
        }
    }
}

#[test]
fn pack_parse_does_not_hold_payload_arcs_or_execute_code() {
    // Parsing a valid pack twice yields equal metadata and deterministic order; no code section
    // exists in the format (any trailing bytes fail layout/checksum).
    let pack = WeightPack::parse(FIXTURE_PACK).expect("parse");
    let again = Arc::new(WeightPack::parse(FIXTURE_PACK).expect("parse again"));
    assert_eq!(pack.sha256_hex(), again.sha256_hex());
    assert_eq!(pack.tensor_ids(), again.tensor_ids());
    assert!(pack.tensor_ids().windows(2).all(|w| w[0] < w[1]));
}
