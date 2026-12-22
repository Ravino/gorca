// SPDX-License-Identifier: GPL-3.0-or-later
//! Quality gate of ADR-0036 §8.1: MRR@10 of the hashed text encoder must reach the lexical
//! baseline on the labelled ru+en corpus, with mean top-5 precision >= 0.60.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss
)]

use std::collections::HashMap;

use gorca_features::{HASH_NGRAM_TEXT, HmacSha256, SessionKey, encode_hash_ngram, normalise_text};
use serde_json::Value;

fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in normalise_text(text).chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn lexical_vectors(texts: &[&str]) -> Vec<Vec<f32>> {
    let mut vocab: Vec<String> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let tokens: Vec<Vec<String>> = texts.iter().map(|t| words(t)).collect();
    for list in &tokens {
        for w in list {
            if !seen.contains_key(w) {
                let idx = vocab.len();
                seen.insert(w.clone(), idx);
                vocab.push(w.clone());
            }
        }
    }
    tokens
        .iter()
        .map(|list| {
            let mut v = vec![0f32; vocab.len()];
            let mut counts: HashMap<usize, f32> = HashMap::new();
            for w in list {
                *counts.entry(seen[w]).or_insert(0.0) += 1.0;
            }
            for (idx, count) in counts {
                v[idx] = count;
            }
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm > 0.0 {
                for x in &mut v {
                    *x /= norm;
                }
            }
            v
        })
        .collect()
}

fn metrics(vectors: &[Vec<f32>], blocks: &[Value], queries: &[Value]) -> (f64, f64) {
    let mut mrr = 0.0;
    let mut p5 = 0.0;
    for q in queries {
        let qid = q["block"].as_str().unwrap();
        let qi = blocks
            .iter()
            .position(|b| b["id"].as_str() == Some(qid))
            .unwrap();
        let relevant: Vec<bool> = blocks
            .iter()
            .map(|b| {
                q["relevant"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r.as_str() == b["id"].as_str())
            })
            .collect();
        let mut scored: Vec<(usize, f32)> = vectors
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != qi)
            .map(|(i, v)| (i, dot(&vectors[qi], v)))
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let rr = scored
            .iter()
            .take(10)
            .position(|(i, _)| relevant[*i])
            .map_or(0.0, |pos| 1.0 / (pos as f64 + 1.0));
        let top5 = scored.iter().take(5).filter(|(i, _)| relevant[*i]).count() as f64 / 5.0;
        mrr += rr;
        p5 += top5;
    }
    let n = queries.len() as f64;
    (mrr / n, p5 / n)
}

#[test]
fn hashed_text_encoder_passes_the_related_quality_gate() {
    let corpus: Value =
        serde_json::from_str(gorca_testkit::RELATED_QUALITY_CORPUS).expect("quality corpus json");
    let blocks = corpus["blocks"].as_array().unwrap();
    let queries = corpus["queries"].as_array().unwrap();
    let texts: Vec<&str> = blocks.iter().map(|b| b["text"].as_str().unwrap()).collect();
    let key_hex = corpus["session_key"].as_str().unwrap();
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&key_hex[2 * i..2 * i + 2], 16).unwrap();
    }
    let session = SessionKey::from_bytes(key);
    let hasher = HmacSha256;
    let hashed: Vec<Vec<f32>> = texts
        .iter()
        .map(|t| {
            encode_hash_ngram(&hasher, &session, HASH_NGRAM_TEXT, t)
                .expect("encode")
                .to_vec()
        })
        .collect();
    let lexical = lexical_vectors(&texts);
    let (h_mrr, h_p5) = metrics(&hashed, blocks, queries);
    let (l_mrr, l_p5) = metrics(&lexical, blocks, queries);
    println!(
        "related quality: hashed MRR@10={h_mrr:.4} P@5={h_p5:.4}; lexical MRR@10={l_mrr:.4} P@5={l_p5:.4}; n={}",
        queries.len()
    );
    let mut per_language = Vec::new();
    for lang in ["en", "ru"] {
        let subset: Vec<Value> = queries
            .iter()
            .filter(|q| q["lang"].as_str() == Some(lang))
            .cloned()
            .collect();
        let (hm, hp) = metrics(&hashed, blocks, &subset);
        let (lm, lp) = metrics(&lexical, blocks, &subset);
        println!(
            "related quality [{lang}]: hashed MRR@10={hm:.4} P@5={hp:.4}; lexical MRR@10={lm:.4} P@5={lp:.4}; n={}",
            subset.len()
        );
        per_language.push((lang, hm, hp, lm, lp));
    }
    // ADR §0.6c gate is the pooled labelled ru+en corpus; per-language floors prevent a
    // collapse in one language (ru P@5 is a known risk reported with the quality evidence).
    assert!(h_p5 >= 0.60, "pooled P@5 {h_p5} < 0.60");
    assert!(
        h_mrr + 1e-12 >= l_mrr,
        "hashed MRR@10 {h_mrr} below lexical baseline {l_mrr}"
    );
    assert!(h_p5 + 1e-12 >= l_p5, "pooled P@5 below lexical baseline");
    for (lang, hm, hp, lm, lp) in per_language {
        assert!(
            hm + 1e-12 >= lm,
            "{lang} hashed MRR@10 {hm} below lexical baseline {lm}"
        );
        assert!(
            hp + 1e-12 >= lp,
            "{lang} hashed P@5 {hp} below lexical baseline {lp}"
        );
        let floor = if lang == "ru" { 0.55 } else { 0.60 };
        assert!(
            hp >= floor,
            "{lang} hashed P@5 {hp} below per-language floor {floor}"
        );
    }
}
