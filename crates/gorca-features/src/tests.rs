// SPDX-License-Identifier: GPL-3.0-or-later
//! Golden, privacy-canary, store-cap and deterministic tests for `gorca-features` (ADR-0036 §3.8).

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

use gorca_model::fact::ContentKey;

use super::*;
use crate::hash::hmac_sha256;
use crate::privacy::{children_bucket, depth_bucket, selected_flags};

fn golden_key() -> SessionKey {
    SessionKey::from_bytes([0x11; 32])
}

/// Keyed hash wrapper that counts calls, to prove eligibility runs before any key/hash work.
struct CountingHash {
    calls: AtomicUsize,
}

impl CountingHash {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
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

#[test]
fn hmac_sha256_matches_rfc4231_case_2() {
    let got = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
    let mut hex = String::new();
    for b in &got {
        std::fmt::Write::write_fmt(&mut hex, format_args!("{b:02x}")).expect("write to string");
    }
    assert_eq!(
        hex,
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
}

#[test]
fn session_key_is_random_debug_redacted_and_stable_from_bytes() {
    let a = SessionKey::generate();
    let b = SessionKey::generate();
    assert_ne!(a.as_bytes(), b.as_bytes());
    let debug = format!("{a:?}");
    assert_eq!(debug, "SessionKey(..)");
    assert!(!debug.contains(&format!("{:02x}", a.as_bytes()[0])));
    let fixed = golden_key();
    assert_eq!(fixed.as_bytes(), &[0x11; 32]);
}

#[test]
fn content_key_matches_independent_reference_goldens() {
    let key = golden_key();
    let h = HmacSha256;
    let cases = [
        (
            Modality::Text,
            "Alpha beta",
            0x71e5_ad8e_ff8a_f62c_f43d_427b_654d_6f60_u128,
        ),
        (
            Modality::Text,
            "Привет мир",
            0xec42_5d18_f2df_243d_56b2_e3df_55d3_9d5d_u128,
        ),
        (
            Modality::Text,
            "Café au lait",
            0xffd3_a53e_9477_d793_58bf_d3e7_1f8d_4ae7_u128,
        ),
        (
            Modality::Struct,
            "role:49 depth:1 children:0 flags:0 app_class:7",
            0xa76d_7a6b_08f5_bc0d_9af0_d8c5_e495_78ab_u128,
        ),
    ];
    for (modality, input, expected) in cases {
        let got = content_key(&h, &key, modality, input);
        assert_eq!(got, ContentKey(expected), "{modality:?} {input:?}");
    }
    // Different modalities and different session keys change the key; same inputs are stable.
    let a = content_key(&h, &key, Modality::Text, "Alpha beta");
    let b = content_key(&h, &key, Modality::Struct, "Alpha beta");
    assert_ne!(a, b);
    let other = SessionKey::from_bytes([0x22; 32]);
    assert_ne!(a, content_key(&h, &other, Modality::Text, "Alpha beta"));
    assert_eq!(a, content_key(&h, &key, Modality::Text, "Alpha beta"));
}

#[test]
fn normalise_text_is_nfc_whitespace_collapsed_case_preserved_and_truncated() {
    assert_eq!(normalise_text("  Cafe\u{301}  au\tlait \n"), "Café au lait");
    assert_eq!(normalise_text("Alpha   BETA"), "Alpha BETA");
    assert_eq!(normalise_text(" \t\n "), "");
    let long = format!("{}{}", "a".repeat(4096), "ZZZ");
    let n = normalise_text(&long);
    assert_eq!(n.chars().count(), 4096);
    assert_eq!(
        content_key(&HmacSha256, &golden_key(), Modality::Text, &n),
        content_key(
            &HmacSha256,
            &golden_key(),
            Modality::Text,
            &normalise_text(&format!("{}{}", "a".repeat(4096), "different"))
        )
    );
    let spaced = format!("{}   {}", "b".repeat(4090), "tail");
    let ns = normalise_text(&spaced);
    assert_eq!(ns.chars().count(), 4095);
    assert!(ns.ends_with(" tail"));
    // Combining forms normalise to the same key.
    assert_eq!(
        content_key(
            &HmacSha256,
            &golden_key(),
            Modality::Text,
            &normalise_text("Café")
        ),
        content_key(
            &HmacSha256,
            &golden_key(),
            Modality::Text,
            &normalise_text("Cafe\u{301}")
        )
    );
}

#[test]
fn structure_tokens_are_deterministic_bucketed_and_selected_flags_only() {
    assert_eq!(
        structure_tokens(49, 0, 1, 0, 7),
        "role:49 depth:1 children:0 flags:0 app_class:7"
    );
    assert_eq!(
        structure_tokens(1, 0, 0, 0, 0),
        "role:1 depth:0 children:0 flags:0 app_class:0"
    );
    assert_eq!(depth_bucket(3), "3");
    assert_eq!(depth_bucket(9), "4+");
    assert_eq!(children_bucket(2), "2-3");
    assert_eq!(children_bucket(7), "4-7");
    assert_eq!(children_bucket(8), "8+");
    // selected bits: 7->bit0, 8->1, 9->2, 11->3, 12->4, 14->5; others ignored.
    let flags = (1 << 7) | (1 << 9) | (1 << 12) | (1 << 10) | (1 << 15);
    assert_eq!(selected_flags(flags), 0b1_0101);
    assert_eq!(selected_flags(0), 0);
}

#[test]
fn hash_ngram_goldens_match_independent_reference() {
    let key = golden_key();
    let h = HmacSha256;
    let v = encode_hash_ngram(&h, &key, HASH_NGRAM_TEXT, "Alpha beta").expect("encode");
    assert_eq!(v.len(), 256);
    let expected: [(usize, f32); 11] = [
        (3, 0.301_511_34),
        (40, 0.301_511_34),
        (64, -0.301_511_34),
        (65, -0.301_511_34),
        (67, -0.301_511_34),
        (75, -0.301_511_34),
        (117, -0.301_511_34),
        (132, 0.301_511_34),
        (149, 0.301_511_34),
        (176, -0.301_511_34),
        (192, 0.301_511_34),
    ];
    for (i, x) in v.iter().enumerate() {
        let want = expected
            .iter()
            .find(|(idx, _)| *idx == i)
            .map_or(0.0f32, |(_, x)| *x);
        assert!((x - want).abs() < 1e-6, "bucket {i}: {x} vs {want}");
    }
    let ru = encode_hash_ngram(&h, &key, HASH_NGRAM_TEXT, "Привет мир").expect("ru");
    assert!((ru[93] - 0.301_511_34).abs() < 1e-6);
    assert!((ru[22] + 0.301_511_34).abs() < 1e-6);

    let s = encode_hash_ngram(
        &h,
        &key,
        HASH_NGRAM_STRUCT,
        "role:49 depth:1 children:0 flags:0 app_class:7",
    )
    .expect("struct");
    assert_eq!(s.len(), 64);
    assert!((s[1] - 0.529_812_94).abs() < 1e-6);
    assert!((s[2] + 0.132_453_24).abs() < 1e-6);
    assert!((s[3] - 0.264_906_47).abs() < 1e-6);
}

#[test]
fn hash_ngram_is_deterministic_key_dependent_and_cosine_sane() {
    let key = golden_key();
    let h = HmacSha256;
    let a = encode_hash_ngram(&h, &key, HASH_NGRAM_TEXT, "Alpha beta").expect("a");
    let a2 = encode_hash_ngram(&h, &key, HASH_NGRAM_TEXT, "Alpha beta").expect("a2");
    assert_eq!(a, a2);
    let norm: f64 = a
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt();
    assert!((norm - 1.0).abs() < 1e-5, "unit norm {norm}");
    let other = SessionKey::from_bytes([0x22; 32]);
    let b = encode_hash_ngram(&h, &other, HASH_NGRAM_TEXT, "Alpha beta").expect("b");
    assert_ne!(a, b);
    let same = encode_hash_ngram(&h, &key, HASH_NGRAM_TEXT, "Alpha beta").expect("same");
    assert!((gorca_vector::cosine(&a, &same) - 1.0).abs() < 1e-5);
    let unrelated =
        encode_hash_ngram(&h, &key, HASH_NGRAM_TEXT, "Quantum chromodynamics").expect("u");
    assert!(
        gorca_vector::cosine(&a, &unrelated) < 0.5,
        "unrelated cosine {}",
        gorca_vector::cosine(&a, &unrelated)
    );
    // Case folding and NFC produce the same vector.
    let nfc = encode_hash_ngram(&h, &key, HASH_NGRAM_TEXT, "CAFÉ AU LAIT").expect("nfc");
    let nfd = encode_hash_ngram(&h, &key, HASH_NGRAM_TEXT, "cafe\u{301} au lait").expect("nfd");
    assert_eq!(nfc, nfd);
    // Empty/unsupported inputs fail closed.
    assert_eq!(
        encode_hash_ngram(&h, &key, HASH_NGRAM_TEXT, " !!! "),
        Err(EncodeError::EmptyInput)
    );
    assert_eq!(
        encode_hash_ngram(
            &h,
            &key,
            EncoderId {
                kind: EncoderKind::HashNgram,
                version: 2,
                dim: 256
            },
            "x"
        ),
        Err(EncodeError::UnsupportedEncoder)
    );
    assert!(
        !EncoderId {
            kind: EncoderKind::HashNgram,
            version: 1,
            dim: 7
        }
        .is_supported()
    );
    assert_eq!(HASH_NGRAM_TEXT.modality(), Some(Modality::Text));
    assert_eq!(HASH_NGRAM_STRUCT.modality(), Some(Modality::Struct));
}

#[test]
fn privacy_policy_excludes_every_canary_rule_before_any_hash_or_key() {
    let base = Candidate {
        role: 49,
        flags: 0,
        depth: 1,
        children: 0,
        app_class: 7,
        name: Some("Public label"),
        desc: Some("public description"),
        text: Some("public leaf text"),
        ..Candidate::default()
    };
    let policy = DefaultPrivacyPolicy;
    assert!(matches!(
        policy.eligibility(&base, Modality::Text),
        Eligibility::Allowed(_)
    ));
    type Case = (fn(&mut Candidate<'_>), Exclusion);
    let cases: [Case; 9] = [
        (|c| c.unknown = true, Exclusion::Unknown),
        (|c| c.password_role = true, Exclusion::PasswordRole),
        (|c| c.inside_password = true, Exclusion::InsidePassword),
        (|c| c.editable_ancestor = true, Exclusion::EditableContent),
        (|c| c.sensitive_app = true, Exclusion::SensitiveApp),
        (|c| c.system_prompt = true, Exclusion::SystemPrompt),
        (|c| c.terminal = true, Exclusion::TerminalContent),
        (|c| c.redacted = true, Exclusion::Redacted),
        (|c| c.secret = true, Exclusion::SecretPattern),
    ];
    for (set, expected) in cases {
        for _modality in [Modality::Text, Modality::Struct] {
            let mut c = base;
            set(&mut c);
            let h = CountingHash::new();
            let outcome = encode_candidate(&h, &golden_key(), &policy, &c);
            match outcome {
                CandidateOutcome::Excluded(e) => assert_eq!(e, expected),
                other => panic!("expected exclusion {expected}, got {other:?}"),
            }
            assert_eq!(
                h.calls(),
                0,
                "no hash/key before eligibility for {expected}"
            );
        }
    }

    // Editable self: name/description allowed, own text excluded; empty editable fails closed.
    let mut editable = base;
    editable.editable = true;
    editable.text = Some("hunter2-editable-canary");
    let Eligibility::Allowed(n) = policy.eligibility(&editable, Modality::Text) else {
        panic!("editable name allowed");
    };
    assert_eq!(n.text, "Public label public description");
    assert!(!n.text.contains("hunter2"));
    let mut editable_empty = base;
    editable_empty.editable = true;
    editable_empty.name = None;
    editable_empty.desc = None;
    assert_eq!(
        policy.eligibility(&editable_empty, Modality::Text),
        Eligibility::Excluded(Exclusion::EditableContent)
    );
    let mut empty = base;
    empty.name = None;
    empty.desc = None;
    empty.text = None;
    assert_eq!(
        policy.eligibility(&empty, Modality::Text),
        Eligibility::Excluded(Exclusion::Empty)
    );
    // Structure view has no raw text and ignores the text fields.
    let mut s = base;
    s.name = Some("hunter2");
    s.text = Some("hunter2");
    let Eligibility::Allowed(si) = policy.eligibility(&s, Modality::Struct) else {
        panic!("struct allowed");
    };
    assert!(!si.text.contains("hunter2"));
    assert!(si.text.starts_with("role:49 depth:1"));

    // Full pipeline: encoding a non-excluded candidate uses exactly two view encodings + keys.
    let h = CountingHash::new();
    let outcome = encode_candidate(&h, &golden_key(), &policy, &base);
    match outcome {
        CandidateOutcome::Encoded(v) => {
            assert_eq!(v.text.encoder, HASH_NGRAM_TEXT);
            assert_eq!(v.structure.encoder, HASH_NGRAM_STRUCT);
            assert_eq!(v.text.vector.len(), 256);
            assert_eq!(v.structure.vector.len(), 64);
        }
        other => panic!("expected encoded, got {other:?}"),
    }
    assert!(h.calls() > 0);
}

#[test]
fn feature_store_enforces_cap_lru_postings_and_drops_without_leaking() {
    let policy = DefaultPrivacyPolicy;
    let key = golden_key();
    let h = HmacSha256;
    let mk = |text: &str| {
        let c = Candidate {
            role: 49,
            name: Some(text),
            ..Candidate::default()
        };
        let CandidateOutcome::Encoded(v) = encode_candidate(&h, &key, &policy, &c) else {
            panic!("encoded fixture");
        };
        v
    };
    let a = mk("Alpha beta");
    let b = mk("Gamma delta");
    let c = mk("Epsilon zeta");
    let entry_bytes = 256 * 4 + ENTRY_OVERHEAD;

    // Budget fits two entries plus postings. Referenced entries cannot be evicted, so a third
    // entry is rejected and the store becomes partial without ever exceeding the cap.
    let mut store = FeatureStore::new(2 * entry_bytes + 16);
    assert_eq!(store.budget(), 2 * entry_bytes + 16);
    assert!(store.insert(a.text.key, a.text.encoder, Arc::clone(&a.text.vector)));
    assert!(store.acquire(a.text.key, a.text.encoder));
    assert!(store.insert(b.text.key, b.text.encoder, Arc::clone(&b.text.vector)));
    assert!(store.acquire(b.text.key, b.text.encoder));
    assert!(store.add_posting(a.text.key, 5));
    assert!(store.add_posting(a.text.key, 2));
    assert!(store.add_posting(a.text.key, 5));
    assert_eq!(store.postings(a.text.key), &[2, 5]);
    assert_eq!(store.refcount(a.text.key, a.text.encoder), Some(1));
    assert!(!store.insert(c.text.key, c.text.encoder, Arc::clone(&c.text.vector)));
    assert!(store.partial());
    assert_eq!(store.len(), 2);
    assert!(store.bytes() <= store.budget());
    assert!(!store.contains(c.text.key, c.text.encoder));

    // A tiny store with a referenced entry rejects a new entry without evicting it.
    let mut tiny = FeatureStore::new(entry_bytes + 4);
    assert!(tiny.insert(a.text.key, a.text.encoder, Arc::clone(&a.text.vector)));
    assert!(tiny.acquire(a.text.key, a.text.encoder));
    assert!(tiny.add_posting(a.text.key, 1));
    assert!(!tiny.insert(b.text.key, b.text.encoder, Arc::clone(&b.text.vector)));
    assert!(tiny.contains(a.text.key, a.text.encoder));

    // Once unreferenced, older entries are evicted LRU to make room for new ones.
    let mut lru = FeatureStore::new(2 * entry_bytes);
    assert!(lru.insert(a.text.key, a.text.encoder, Arc::clone(&a.text.vector)));
    assert!(lru.insert(b.text.key, b.text.encoder, Arc::clone(&b.text.vector)));
    assert_eq!(lru.refcount(b.text.key, b.text.encoder), Some(0));
    assert!(lru.get(b.text.key, b.text.encoder).is_some());
    assert!(lru.insert(c.text.key, c.text.encoder, Arc::clone(&c.text.vector)));
    assert_eq!(lru.len(), 2);
    assert_eq!(lru.evictions(), 1);
    assert!(!lru.contains(a.text.key, a.text.encoder));
    assert!(lru.contains(b.text.key, b.text.encoder));
    assert!(lru.contains(c.text.key, c.text.encoder));

    // Oversize entry is never stored.
    let huge = Arc::from(vec![0.0f32; 256]);
    let mut small = FeatureStore::new(10);
    assert!(!small.insert(a.text.key, a.text.encoder, huge));
    assert!(small.partial());
    assert_eq!(small.len(), 0);

    // Wrong dimension rejected without setting partial.
    let mut dimstore = FeatureStore::new(DEFAULT_STORE_BUDGET);
    assert!(!dimstore.insert(a.text.key, a.text.encoder, Arc::from(vec![0.0f32; 64])));
    assert!(!dimstore.partial());
    assert_eq!(dimstore.len(), 0);

    // Drop key removes vectors and postings; clear resets accounting; Debug has no content.
    lru.add_posting(b.text.key, 9);
    lru.drop_key(b.text.key);
    assert!(!lru.contains(b.text.key, b.text.encoder));
    assert!(lru.postings(b.text.key).is_empty());
    assert!(lru.bytes() <= lru.budget());
    let debug = format!("{lru:?}");
    assert!(debug.contains("FeatureStore"));
    assert!(!debug.contains("Gamma"));
    assert!(!debug.contains("gamma"));
    lru.clear();
    assert_eq!(lru.len(), 0);
    assert_eq!(lru.bytes(), 0);
    assert!(!lru.partial());
}

#[test]
fn metadata_only_store_accounts_vectors_without_retaining_them() {
    let key = ContentKey(7);
    let encoder = HASH_NGRAM_TEXT;
    let vector: Arc<[f32]> = Arc::from(vec![0.25f32; 256]);
    let entry_bytes = 256 * 4 + ENTRY_OVERHEAD;
    let mut store = FeatureStore::new_metadata_only(entry_bytes + 4);
    assert!(store.insert(key, encoder, Arc::clone(&vector)));
    assert!(store.acquire(key, encoder));
    assert!(store.add_posting(key, 3));
    assert_eq!(store.len(), 1);
    assert_eq!(store.postings(key), &[3]);
    assert_eq!(store.refcount(key, encoder), Some(1));
    assert_eq!(store.bytes(), entry_bytes + 4);
    assert!(store.entry(key, encoder).is_none());
    assert!(store.get(key, encoder).is_none());
    // Replacement still validates dimensions and keeps the same byte accounting.
    assert!(!store.insert(key, encoder, Arc::from(vec![0.0f32; 64])));
    assert!(store.insert(key, encoder, Arc::clone(&vector)));
    assert!(store.bytes() <= store.budget());
    store.drop_key(key);
    assert_eq!(store.bytes(), 0);
    assert!(!store.contains(key, encoder));
}

#[test]
fn feature_store_posting_cap_and_default_budget() {
    let store = FeatureStore::default();
    assert_eq!(store.budget(), 96 * 1024 * 1024);
    let v = EncodedViews {
        text: EncodedVector {
            key: ContentKey(1),
            encoder: HASH_NGRAM_STRUCT,
            vector: Arc::from(vec![0.0f32; 64]),
        },
        structure: EncodedVector {
            key: ContentKey(2),
            encoder: HASH_NGRAM_STRUCT,
            vector: Arc::from(vec![0.0f32; 64]),
        },
    };
    let entry_bytes = 64 * 4 + ENTRY_OVERHEAD;
    let mut store = FeatureStore::new(entry_bytes + 4);
    assert!(store.insert(v.text.key, v.text.encoder, Arc::clone(&v.text.vector)));
    assert!(store.add_posting(v.text.key, 1));
    assert!(
        !store.add_posting(v.text.key, 2),
        "posting would exceed the hard cap"
    );
    assert!(store.partial());
    assert!(store.bytes() <= store.budget());
    assert_eq!(store.postings(v.text.key), &[1]);
    assert!(
        store.add_posting(v.text.key, 1),
        "duplicate posting adds no bytes"
    );
    assert_eq!(store.release(v.text.key, v.text.encoder), 0);
}
