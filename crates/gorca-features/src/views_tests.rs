// SPDX-License-Identifier: GPL-3.0-or-later
//! Layout/Code view goldens, multi-view pipeline and Layout text-free tests (ADR-0037 §3.2).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    clippy::items_after_statements
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

use crate::encoder::{EncodedMultiViews, EncoderKind, HASH_CODE, HASH_LAYOUT};
use crate::hash::{HmacSha256, KeyedHash, SessionKey, content_key};
use crate::privacy::{
    Candidate, DefaultPrivacyPolicy, Eligibility, Exclusion, Modality, PrivacyPolicy,
};
use crate::views::{LayoutFeatures, code_tokens, layout_tokens};
use crate::{CandidateOutcome, EncodedViews, ViewsOutcome, encode_candidate, encode_views};

const GOLDENS: &str = include_str!("../../../tools/research/representation/content_vectors.json");

fn goldens() -> Value {
    serde_json::from_str(GOLDENS).expect("golden json")
}

fn golden_key(g: &Value) -> SessionKey {
    let bytes = g["session_key"].as_str().expect("session key");
    let mut raw = [0u8; 32];
    for (i, slot) in raw.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&bytes[i * 2..i * 2 + 2], 16).expect("hex");
    }
    SessionKey::from_bytes(raw)
}

fn hex_u128(v: &Value) -> u128 {
    u128::from_str_radix(v.as_str().expect("hex"), 16).expect("u128")
}

fn f32_vec(v: &Value) -> Vec<f32> {
    v.as_array()
        .expect("array")
        .iter()
        .map(|x| x.as_f64().expect("number") as f32)
        .collect()
}

fn assert_f32_eq(got: &[f32], want: &[f32], what: &str) {
    assert_eq!(got.len(), want.len(), "{what} len");
    for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
        assert_eq!(g.to_bits(), w.to_bits(), "{what}[{i}] {g} vs {w}");
    }
}

#[derive(Default)]
struct CountingHash {
    calls: AtomicUsize,
}

impl CountingHash {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl KeyedHash for CountingHash {
    fn keyed_hash(&self, key: &SessionKey, domain: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        self.calls.fetch_add(1, Ordering::Relaxed);
        HmacSha256.keyed_hash(key, domain, parts)
    }
}

fn layout_features_from_json(v: &Value) -> LayoutFeatures {
    let bounds = match &v["bounds"] {
        Value::Null => None,
        arr => {
            let xs: Vec<i16> = arr
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_i64().unwrap() as i16)
                .collect();
            Some([xs[0], xs[1], xs[2], xs[3]])
        }
    };
    LayoutFeatures {
        role: v["role"].as_u64().unwrap() as u16,
        flags: v["flags"].as_u64().unwrap() as u16,
        depth: v["depth"].as_u64().unwrap() as u8,
        children: v["children"].as_u64().unwrap() as u16,
        bounds,
    }
}

#[test]
fn layout_goldens_match_python_byte_exactly() {
    let g = goldens();
    let key = golden_key(&g);
    let hasher = HmacSha256;
    assert_eq!(g["constants"]["fusion_version"].as_str(), Some("fusion.v1"));
    for case in g["layout_cases"].as_array().expect("layout cases") {
        let features = layout_features_from_json(&case["features"]);
        let tokens = layout_tokens(&features);
        assert_eq!(tokens, case["tokens"].as_str().unwrap());
        let vec = crate::encode_layout(&hasher, &key, &features).expect("layout vector");
        assert_f32_eq(&vec, &f32_vec(&case["vector"]), "layout vector");
        let k = content_key(&hasher, &key, Modality::Layout, &tokens);
        assert_eq!(k.0, hex_u128(&case["key"]));
        // HASH_LAYOUT via the generic encoder entry point.
        let via_id = encode_layout_direct(&hasher, &key, &tokens);
        assert_f32_eq(&via_id, &vec, "layout tokens helper");
    }
    assert_eq!(HASH_LAYOUT.kind, EncoderKind::HashLayout);
    assert_eq!(HASH_LAYOUT.dim, 64);
    assert_eq!(HASH_LAYOUT.modality(), Some(Modality::Layout));
    assert!(HASH_LAYOUT.is_supported());
    assert_eq!(HASH_LAYOUT.version, 1);
}

fn encode_layout_direct(hasher: &dyn KeyedHash, session: &SessionKey, tokens: &str) -> Arc<[f32]> {
    crate::encode_layout_tokens(hasher, session, tokens).expect("layout tokens encode")
}

#[test]
fn code_goldens_match_python_byte_exactly() {
    let g = goldens();
    let key = golden_key(&g);
    let hasher = HmacSha256;
    for case in g["code_cases"].as_array().expect("code cases") {
        let input = case["input"].as_str().unwrap();
        let toks: Vec<String> = case["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(code_tokens(input), toks, "tokens for {input:?}");
        let vec = crate::encode_code(&hasher, &key, input).expect("code vector");
        assert_f32_eq(&vec, &f32_vec(&case["vector"]), "code vector");
        assert_eq!(crate::normalise_text(input), input);
        let k = content_key(&hasher, &key, Modality::Code, input);
        assert_eq!(k.0, hex_u128(&case["key"]));
    }
    assert_eq!(HASH_CODE.kind, EncoderKind::HashCode);
    assert_eq!(HASH_CODE.dim, 64);
    assert_eq!(HASH_CODE.modality(), Some(Modality::Code));
    assert!(HASH_CODE.is_supported());
    // Symbol runs split deterministically at 8 scalars.
    assert_eq!(
        code_tokens(">>>>>>>>>>"),
        vec!["s:>>>>>>>>".to_owned(), "s:>>".to_owned()]
    );
    assert_eq!(code_tokens("   "), Vec::<String>::new());
    assert!(crate::encode_code(&hasher, &key, "   ").is_err());
    assert_eq!(
        code_tokens("foo_bar-baz"),
        vec!["u:foo", "s:_", "u:bar", "s:-", "u:baz"]
    );
    assert_eq!(code_tokens("X = 1;"), vec!["u:x", "s:=", "u:1", "s:;"]);
}

#[test]
fn modality_tags_and_encoder_ids_extend_without_changing_existing() {
    assert_eq!(Modality::Text.tag(), b"text/v1");
    assert_eq!(Modality::Struct.tag(), b"struct/v1");
    assert_eq!(Modality::Layout.tag(), b"layout/v1");
    assert_eq!(Modality::Code.tag(), b"code/v1");
    assert_eq!(Modality::Ocr.tag(), b"ocr/v1");
    assert_eq!(crate::HASH_NGRAM_TEXT.modality(), Some(Modality::Text));
    assert_eq!(crate::HASH_NGRAM_STRUCT.modality(), Some(Modality::Struct));
    assert_eq!(crate::HASH_NGRAM_TEXT.encoder_kind_name(), "hash_ngram");
    assert_eq!(EncoderKind::HashNgram, crate::HASH_NGRAM_TEXT.kind);
    assert!(
        !crate::EncoderId {
            kind: EncoderKind::HashLayout,
            version: 2,
            dim: 64
        }
        .is_supported()
    );
    assert_eq!(
        crate::EncoderId {
            kind: EncoderKind::HashCode,
            version: 1,
            dim: 32
        }
        .modality(),
        None
    );
}

trait EncoderKindName {
    fn encoder_kind_name(self) -> &'static str;
}

impl EncoderKindName for crate::EncoderId {
    fn encoder_kind_name(self) -> &'static str {
        match self.kind {
            EncoderKind::HashNgram => "hash_ngram",
            EncoderKind::HashLayout => "hash_layout",
            EncoderKind::HashCode => "hash_code",
        }
    }
}

#[test]
fn text_struct_goldens_from_python_and_0_6_pipeline_are_byte_identical() {
    let g = goldens();
    let key = golden_key(&g);
    let hasher = HmacSha256;
    for case in g["text_struct_cases"].as_array().unwrap() {
        let kind = case["kind"].as_str().unwrap();
        let input = case["input"].as_str().unwrap();
        let (encoder, modality) = if kind == "text" {
            (crate::HASH_NGRAM_TEXT, Modality::Text)
        } else {
            (crate::HASH_NGRAM_STRUCT, Modality::Struct)
        };
        let vec = crate::encode_hash_ngram(&hasher, &key, encoder, input).unwrap();
        assert_f32_eq(&vec, &f32_vec(&case["vector"]), kind);
        assert_eq!(
            content_key(&hasher, &key, modality, input).0,
            hex_u128(&case["key"])
        );
    }
    // Existing 0.6 encode_candidate vs 0.7 encode_views for text/struct bytes.
    let candidate = Candidate {
        role: 49,
        flags: 0,
        depth: 1,
        children: 0,
        app_class: 7,
        bounds: None,
        name: Some("Alpha beta"),
        desc: Some("public description"),
        text: Some("leaf text"),
        code: None,
        ..Candidate::default()
    };
    let policy = DefaultPrivacyPolicy;
    let CandidateOutcome::Encoded(EncodedViews { text, structure }) =
        encode_candidate(&hasher, &key, &policy, &candidate)
    else {
        panic!("0.6 encode");
    };
    let ViewsOutcome::Views(multi) = encode_views(&hasher, &key, &policy, &candidate) else {
        panic!("multi encode");
    };
    let multi_text = multi.text.as_ref().expect("text");
    let multi_struct = multi.structure.as_ref().expect("struct");
    assert_eq!(multi_text.key, text.key);
    assert_eq!(multi_text.encoder, text.encoder);
    assert_f32_eq(&multi_text.vector, &text.vector, "text unchanged");
    assert_eq!(multi_struct.key, structure.key);
    assert_eq!(multi_struct.encoder, structure.encoder);
    assert_f32_eq(&multi_struct.vector, &structure.vector, "struct unchanged");
    assert!(multi.layout.is_some());
    assert!(multi.code.is_none());
    assert_eq!(multi.mask(), 0b0111);
    // CandidateOutcome isn't imported in encoder module scope of this test; use fully qualified.
}

#[test]
fn encode_views_multi_mask_empty_text_and_role_rules() {
    let g = goldens();
    let key = golden_key(&g);
    let policy = DefaultPrivacyPolicy;
    let hasher = CountingHash::default();
    // Code role with code text: all four active views present, Ocr reserved.
    let code_candidate = Candidate {
        role: 12,
        flags: 0,
        depth: 1,
        children: 0,
        app_class: 3,
        bounds: Some([10, 20, 120, 40]),
        name: Some("parser"),
        desc: None,
        text: None,
        code: Some("fn f(a: &[u8]) -> i32 { 42 }"),
        ..Candidate::default()
    };
    let ViewsOutcome::Views(multi) = encode_views(&hasher, &key, &policy, &code_candidate) else {
        panic!("encoded");
    };
    assert_eq!(multi.mask(), 0b1111);
    assert!(multi.code.is_some());
    let code = multi.code.as_ref().unwrap();
    assert_eq!(code.encoder, HASH_CODE);
    let expected_code_text = "fn f(a: &[u8]) -> i32 { 42 }";
    assert_eq!(
        code.key,
        content_key(&HmacSha256, &key, Modality::Code, expected_code_text)
    );
    assert_eq!(
        multi.layout.as_ref().unwrap().key,
        content_key(
            &HmacSha256,
            &key,
            Modality::Layout,
            &layout_tokens(&LayoutFeatures {
                role: 12,
                flags: 0,
                depth: 1,
                children: 0,
                bounds: Some([10, 20, 120, 40]),
            })
        )
    );
    // Text-empty non-code node keeps Struct + Layout only.
    let empty_text = Candidate {
        role: 49,
        flags: 0,
        depth: 1,
        children: 0,
        app_class: 3,
        bounds: None,
        ..Candidate::default()
    };
    let h2 = CountingHash::default();
    let ViewsOutcome::Views(multi2) = encode_views(&h2, &key, &policy, &empty_text) else {
        panic!("encoded empty text");
    };
    assert_eq!(multi2.mask(), 0b0110);
    assert!(multi2.text.is_none());
    assert!(multi2.structure.is_some());
    assert!(multi2.layout.is_some());
    assert!(multi2.code.is_none());
    assert!(h2.calls() > 0);
    // Code content only for roles 12 and 39.
    for role in [49u16, 23, 66, 28] {
        let c = Candidate {
            role,
            code: Some("fn canary() {}"),
            ..Candidate::default()
        };
        assert_eq!(
            policy.eligibility(&c, Modality::Code),
            Eligibility::Excluded(Exclusion::Empty)
        );
    }
    for role in [12u16, 39] {
        let c = Candidate {
            role,
            code: Some("x = 1;"),
            ..Candidate::default()
        };
        assert!(matches!(
            policy.eligibility(&c, Modality::Code),
            Eligibility::Allowed(_)
        ));
    }
    // Ocr is reserved and never produced; its eligibility fails closed.
    let probe = Candidate {
        role: 49,
        ..Candidate::default()
    };
    assert_eq!(
        policy.eligibility(&probe, Modality::Ocr),
        Eligibility::Excluded(Exclusion::Reserved)
    );
    assert_eq!(multi.mask() & crate::VIEW_MASK_OCR, 0);
}

#[test]
fn policy_exclusions_run_before_any_key_or_hash_for_all_views() {
    let g = goldens();
    let key = golden_key(&g);
    let policy = DefaultPrivacyPolicy;
    let base = Candidate {
        role: 12,
        flags: 0,
        depth: 1,
        children: 0,
        app_class: 1,
        bounds: Some([1, 2, 3, 4]),
        name: Some("Public label"),
        desc: Some("public"),
        text: Some("public text"),
        code: Some("let x = 1;"),
        ..Candidate::default()
    };
    type Case = (fn(&mut Candidate<'_>), Exclusion);
    let cases: [Case; 8] = [
        (|c| c.unknown = true, Exclusion::Unknown),
        (|c| c.password_role = true, Exclusion::PasswordRole),
        (|c| c.inside_password = true, Exclusion::InsidePassword),
        (|c| c.sensitive_app = true, Exclusion::SensitiveApp),
        (|c| c.system_prompt = true, Exclusion::SystemPrompt),
        (|c| c.terminal = true, Exclusion::TerminalContent),
        (|c| c.redacted = true, Exclusion::Redacted),
        (|c| c.secret = true, Exclusion::SecretPattern),
    ];
    for (set, expected) in cases {
        let mut c = base;
        set(&mut c);
        let h = CountingHash::default();
        match encode_views(&h, &key, &policy, &c) {
            ViewsOutcome::Excluded(e) => assert_eq!(e, expected),
            other => panic!("expected {expected}, got {other:?}"),
        }
        assert_eq!(
            h.calls(),
            0,
            "no key/hash before eligibility for {expected}"
        );
    }
}

#[test]
fn layout_view_is_text_free_invariant_and_geometry_bucketed() {
    let g = goldens();
    let key = golden_key(&g);
    let hasher = HmacSha256;
    let policy = DefaultPrivacyPolicy;
    let a = Candidate {
        role: 23,
        flags: 1 << 7,
        depth: 2,
        children: 3,
        app_class: 1,
        bounds: Some([10, 20, 120, 40]),
        name: Some("garden-canary-name"),
        desc: Some("garden-canary-desc"),
        text: Some("garden-canary-text"),
        ..Candidate::default()
    };
    let mut b = a;
    b.name = Some("different name");
    b.desc = None;
    b.text = Some("another text with canary");
    b.app_class = 999;
    b.bounds = Some([999, -50, 120, 40]); // x,y ignored; same shape/size
    let Eligibility::Allowed(la) = policy.eligibility(&a, Modality::Layout) else {
        panic!("layout a");
    };
    let Eligibility::Allowed(lb) = policy.eligibility(&b, Modality::Layout) else {
        panic!("layout b");
    };
    assert_eq!(la.text, lb.text);
    assert!(!la.text.contains("canary"));
    let fa = LayoutFeatures {
        role: a.role,
        flags: a.flags,
        depth: a.depth,
        children: a.children,
        bounds: a.bounds,
    };
    let fb = LayoutFeatures {
        role: b.role,
        flags: b.flags,
        depth: b.depth,
        children: b.children,
        bounds: b.bounds,
    };
    let va = crate::encode_layout(&hasher, &key, &fa).unwrap();
    let vb = crate::encode_layout(&hasher, &key, &fb).unwrap();
    assert_f32_eq(&va, &vb, "layout invariant under text/app changes");
    assert_eq!(
        content_key(&hasher, &key, Modality::Layout, &la.text),
        content_key(&hasher, &key, Modality::Layout, &lb.text)
    );
    // Changing shape or size bucket changes the tokens.
    assert_ne!(
        layout_tokens(&LayoutFeatures {
            bounds: Some([0, 0, 120, 40]),
            ..fa
        }),
        layout_tokens(&LayoutFeatures {
            bounds: Some([0, 0, 40, 120]),
            ..fa
        })
    );
    assert_ne!(
        layout_tokens(&LayoutFeatures {
            bounds: Some([0, 0, 10, 10]),
            ..fa
        }),
        layout_tokens(&LayoutFeatures {
            bounds: Some([0, 0, 200, 200]),
            ..fa
        })
    );
    // Exact bucket table.
    let tok = |bounds| {
        layout_tokens(&LayoutFeatures {
            role: 1,
            flags: 0,
            depth: 0,
            children: 0,
            bounds,
        })
    };
    assert!(tok(None).ends_with("bounds:absent size:0"));
    assert!(tok(Some([0, 0, 0, 10])).ends_with("bounds:degenerate size:9..=32"));
    assert!(tok(Some([0, 0, -5, -5])).ends_with("bounds:degenerate size:0"));
    assert!(tok(Some([0, 0, 10, 10])).ends_with("bounds:square size:9..=32"));
    assert!(tok(Some([0, 0, 30, 40])).ends_with("bounds:square size:33..=128"));
    assert!(tok(Some([0, 0, 120, 40])).ends_with("bounds:wide size:33..=128"));
    assert!(tok(Some([0, 0, 40, 120])).ends_with("bounds:tall size:33..=128"));
    assert!(tok(Some([0, 0, 200, 200])).ends_with("bounds:square size:>128"));
    assert!(tok(Some([0, 0, 6, 8])).ends_with("bounds:square size:1..=8"));
    // Depth/children bucket boundaries and selected flags.
    let t = layout_tokens(&LayoutFeatures {
        role: 49,
        flags: (1 << 7) | (1 << 14),
        depth: 9,
        children: 9,
        bounds: None,
    });
    assert_eq!(
        t,
        "role:49 depth:4+ children:8+ flags:33 bounds:absent size:0"
    );
}

#[test]
fn editable_and_empty_text_keep_layout_but_drop_text_canary() {
    let g = goldens();
    let key = golden_key(&g);
    let policy = DefaultPrivacyPolicy;
    let hasher = CountingHash::default();
    let mut editable = Candidate {
        role: 12,
        flags: 1 << 12,
        depth: 1,
        children: 0,
        app_class: 2,
        bounds: Some([1, 1, 20, 10]),
        name: Some("Field label"),
        desc: None,
        text: Some("hunter2-text-canary"),
        code: Some("hunter2-code-canary"),
        editable: true,
        ..Candidate::default()
    };
    let ViewsOutcome::Views(multi) = encode_views(&hasher, &key, &policy, &editable) else {
        panic!("editable views");
    };
    // Text keeps the allowed name only; editable code produces no Code view; layout remains.
    assert!(multi.text.is_some());
    assert!(multi.code.is_none());
    assert!(multi.layout.is_some());
    assert_eq!(
        multi.text.as_ref().unwrap().key,
        content_key(&HmacSha256, &key, Modality::Text, "Field label")
    );
    // Non-editable Code role with code text gets Code from code text only (name/desc ignored).
    let mut code_only = editable;
    code_only.editable = false;
    code_only.name = Some("Field label");
    code_only.desc = Some("public description");
    let ViewsOutcome::Views(multi_code) = encode_views(&hasher, &key, &policy, &code_only) else {
        panic!("code views");
    };
    assert_eq!(
        multi_code.code.as_ref().unwrap().key,
        content_key(&HmacSha256, &key, Modality::Code, "hunter2-code-canary")
    );
    // Empty code text with a label still produces no Code view (label/desc never synthesize).
    let mut empty_code = code_only;
    empty_code.code = Some("   ");
    let ViewsOutcome::Views(multi_empty_code) = encode_views(&hasher, &key, &policy, &empty_code)
    else {
        panic!("empty code views");
    };
    assert!(multi_empty_code.code.is_none());
    assert!(multi_empty_code.text.is_some());
    // Editable self with no name/desc: text/code excluded, struct+layout remain.
    editable.name = None;
    editable.desc = None;
    let ViewsOutcome::Views(multi2) = encode_views(&hasher, &key, &policy, &editable) else {
        panic!("editable empty views");
    };
    assert!(multi2.text.is_none());
    assert!(multi2.code.is_none());
    assert!(multi2.structure.is_some());
    assert!(multi2.layout.is_some());
    // Editable ancestor: text/code excluded, layout/struct still present for the node.
    let mut descendant = editable;
    descendant.editable = false;
    descendant.editable_ancestor = true;
    descendant.role = 49;
    let ViewsOutcome::Views(multi3) = encode_views(&hasher, &key, &policy, &descendant) else {
        panic!("descendant views");
    };
    assert!(multi3.text.is_none());
    assert!(multi3.structure.is_some());
    assert!(multi3.layout.is_some());
}

#[test]
fn multi_view_result_debug_has_no_text_or_vectors() {
    let g = goldens();
    let key = golden_key(&g);
    let policy = DefaultPrivacyPolicy;
    let candidate = Candidate {
        role: 12,
        name: Some("secret-name-canary"),
        code: Some("canary-code"),
        ..Candidate::default()
    };
    let ViewsOutcome::Views(multi) = encode_views(&HmacSha256, &key, &policy, &candidate) else {
        panic!("views");
    };
    let debug = format!("{multi:?}");
    assert!(debug.contains("EncodedMultiViews"));
    assert!(!debug.contains("canary"));
    assert!(!debug.contains("0."));
    assert_eq!(multi.mask(), 0b1111);
    assert!(!multi.is_empty());
    let empty = EncodedMultiViews {
        text: None,
        structure: None,
        layout: None,
        code: None,
    };
    assert!(empty.is_empty());
}

#[test]
fn candidate_debug_redacts_all_raw_text_fields() {
    let candidate = Candidate {
        role: 39,
        name: Some("name-canary"),
        desc: Some("desc-canary"),
        text: Some("text-canary"),
        code: Some("code-canary"),
        ..Candidate::default()
    };
    let debug = format!("{candidate:?}");
    assert!(debug.contains("Candidate"));
    for canary in ["name-canary", "desc-canary", "text-canary", "code-canary"] {
        assert!(!debug.contains(canary), "Debug leaked {canary}: {debug}");
    }
    assert!(debug.contains("name_len"));
    assert!(debug.contains("code_len"));
    let normalised = crate::privacy::NormalisedInput {
        modality: Modality::Text,
        text: "normalised-canary".to_owned(),
    };
    let debug = format!("{normalised:?}");
    assert!(!debug.contains("normalised-canary"), "{debug}");
    assert!(debug.contains("text_len"));
}
