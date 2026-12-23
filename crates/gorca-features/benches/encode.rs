// SPDX-License-Identifier: GPL-3.0-or-later
//! Caller-side feature encoding benchmark (ADR-0038 CD-B3): scalar `HashNgramV1` text and
//! structure encoding. The encoders stay scalar by ADR-0038 section 2.4 (hashing, not
//! arithmetic) and carry no `gorca-cpu` dependency.
//!
//! Run: `cargo bench -p gorca-features --bench encode`.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use gorca_features::{
    HASH_NGRAM_STRUCT, HASH_NGRAM_TEXT, HmacSha256, SessionKey, encode_hash_ngram,
};

fn encode(c: &mut Criterion) {
    let mut group = c.benchmark_group("encode");
    let session = SessionKey::from_bytes([0x5a; 32]);
    let text = "garden watering guide for summer plants and soil moisture schedule";
    let structure = "paragraph listitem link button heading documentweb text";
    group.bench_function(BenchmarkId::new("text", HASH_NGRAM_TEXT.dim), |b| {
        b.iter(|| {
            black_box(encode_hash_ngram(&HmacSha256, &session, HASH_NGRAM_TEXT, text).unwrap());
        });
    });
    group.bench_function(BenchmarkId::new("struct", HASH_NGRAM_STRUCT.dim), |b| {
        b.iter(|| {
            black_box(
                encode_hash_ngram(&HmacSha256, &session, HASH_NGRAM_STRUCT, structure).unwrap(),
            );
        });
    });
    group.finish();
}

criterion_group!(benches, encode);
criterion_main!(benches);
