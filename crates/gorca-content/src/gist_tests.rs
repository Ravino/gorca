// SPDX-License-Identifier: GPL-3.0-or-later
//! Extractive MMR gist tests: determinism, privacy, disclosure and bounds.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::error::ContentError;
use crate::gist::*;

fn cand(source: u32, text: &str) -> GistCandidate {
    GistCandidate {
        source_index: source,
        text: text.to_owned(),
        secret: false,
        redacted: false,
    }
}

#[test]
fn gist_is_deterministic_and_discloses_scope_and_length() {
    let candidates = vec![
        cand(0, "The garden has roses. It also has tulips."),
        cand(1, "Roses need sunlight and water. Tulips bloom in spring."),
        cand(2, "The garden path is narrow."),
    ];
    let params = GistParams::v1();
    let a = extractive_gist(&candidates, GistScopeKind::Document, false, &params).expect("gist");
    let b = extractive_gist(&candidates, GistScopeKind::Document, false, &params).expect("again");
    assert_eq!(a, b);
    assert_eq!(a.version, GIST_VERSION);
    assert!(!a.sentences.is_empty());
    assert!(a.sentences.len() <= GIST_BASIC_SENTENCES);
    assert_eq!(a.disclosure.scope, GistScopeKind::Document);
    assert!(!a.disclosure.expanded);
    assert_eq!(a.disclosure.candidates, 3);
    assert!(a.disclosure.available_sentences as usize >= a.sentences.len());
    assert_eq!(a.disclosure.included_sentences as usize, a.sentences.len());
    assert!(a.disclosure.truncated);
    assert_eq!(
        a.disclosure.included_chars,
        a.sentences.iter().map(|s| s.chars).sum::<u32>()
    );
    // Sentences are returned in source order.
    let order: Vec<(u32, u32)> = a
        .sentences
        .iter()
        .map(|s| (s.source_index, s.sentence_index))
        .collect();
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert_eq!(order, sorted);
    let expanded =
        extractive_gist(&candidates, GistScopeKind::Document, true, &params).expect("expanded");
    assert!(expanded.disclosure.expanded);
    assert!(expanded.sentences.len() >= a.sentences.len());
}

#[test]
fn gist_never_reads_secret_or_redacted_content() {
    let secret_canary = "SECRET-CANARY-42";
    let redacted_canary = "REDACTED-CANARY-7";
    let mut secret = cand(0, secret_canary);
    secret.secret = true;
    let mut redacted = cand(1, redacted_canary);
    redacted.redacted = true;
    let candidates = vec![
        cand(2, "Public sentence one. Public sentence two."),
        secret,
        redacted,
        cand(3, "   "),
    ];
    let gist = extractive_gist(&candidates, GistScopeKind::Section, true, &GistParams::v1())
        .expect("gist");
    let joined: String = gist.sentences.iter().map(|s| s.text.as_str()).collect();
    assert!(!joined.contains(secret_canary));
    assert!(!joined.contains(redacted_canary));
    assert_eq!(gist.disclosure.filtered_secret, 1);
    assert_eq!(gist.disclosure.filtered_redacted, 1);
    assert_eq!(gist.disclosure.filtered_empty, 1);
    assert!(gist.sentences.iter().all(|s| s.source_index == 2));
    let debug = format!("{gist:?}");
    assert!(!debug.contains(secret_canary));
    assert!(!debug.contains(redacted_canary));
}

#[test]
fn gist_mmr_prefers_non_duplicate_sentences() {
    let candidates = vec![
        cand(0, "Alpha beta gamma delta. Alpha beta gamma delta."),
        cand(1, "Alpha beta gamma delta."),
        cand(2, "Zeta eta theta iota kappa lambda."),
    ];
    let mut params = GistParams::v1();
    params.basic_sentences = 2;
    params.expanded_sentences = 3;
    params.lambda_milli = 500;
    let gist = extractive_gist(&candidates, GistScopeKind::Document, false, &params).expect("gist");
    assert_eq!(gist.sentences.len(), 2);
    let has_zeta = gist.sentences.iter().any(|s| s.text.contains("Zeta"));
    assert!(
        has_zeta,
        "redundancy penalty must select the distinct sentence"
    );
    let alpha_count = gist
        .sentences
        .iter()
        .filter(|s| s.text.contains("Alpha"))
        .count();
    assert_eq!(alpha_count, 1, "duplicate sentence should not be repeated");
}

#[test]
fn gist_respects_char_budget_and_clips_long_sentences() {
    let long = format!("{} end.", "word ".repeat(200));
    let candidates = vec![cand(0, &long), cand(1, "Short second sentence.")];
    let mut params = GistParams::v1();
    params.max_sentence_chars = 40;
    params.basic_chars = 80;
    params.expanded_chars = 80;
    params.basic_sentences = 2;
    params.expanded_sentences = 2;
    let gist = extractive_gist(&candidates, GistScopeKind::Document, false, &params).expect("gist");
    assert!(gist.sentences.iter().all(|s| s.chars <= 40));
    assert!(gist.disclosure.included_chars <= 80);
    assert_eq!(gist.sentences.len(), 2);
    assert!(gist.sentences.iter().any(|s| s.text.ends_with('…')));
}

#[test]
fn gist_rejects_invalid_params_and_too_many_candidates() {
    let candidates = vec![cand(0, "One sentence.")];
    let mut params = GistParams::v1();
    params.lambda_milli = 1001;
    assert_eq!(
        extractive_gist(&candidates, GistScopeKind::Document, false, &params),
        Err(ContentError::InvalidGist)
    );
    let mut params = GistParams::v1();
    params.max_candidates = 1;
    let too_many = vec![cand(0, "One."), cand(1, "Two.")];
    assert_eq!(
        extractive_gist(&too_many, GistScopeKind::Document, false, &params),
        Err(ContentError::InvalidGist)
    );
}
