// SPDX-License-Identifier: GPL-3.0-or-later
//! Caller-side content scan benchmarks (ADR-0038 CD-B3): fused lazy kNN (10k/100k),
//! semantic alternative (10k) and Related v2 warm ranking (10k), over the sparse synthetic
//! candidate shapes used by the CB-6 performance harness.
//!
//! Run: `cargo bench -p gorca-content --bench scan`. Conditions (load/governor) must be
//! recorded with the numbers; see `docs/reports/2026-12-23-asm-simd-engineer-block08b2.md`.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::print_stdout
)]

use std::hint::black_box;
use std::sync::Arc;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use gorca_content::{
    EnrichParams, FuseParams, RelatedQuery, RelatedV2Params, SIMILARITY_V2, SemanticAltParams,
    VIEW_COUNT, View, ViewSet, knn_fused, rank_related_v2, semantic_alternative,
};

fn unit_view(mask: u8, seed: u64) -> ViewSet {
    let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
    let mut actual = 0u8;
    for view in [View::Text, View::Struct, View::Layout, View::Code] {
        if mask & view.bit() == 0 {
            continue;
        }
        let dim = view.dim();
        let mut data = vec![0.0f32; dim];
        let idx =
            usize::try_from((seed.wrapping_mul(31) + u64::from(view as u8)) % dim as u64).unwrap();
        data[idx] = 1.0;
        vectors[view.index()] = Some(data.into());
        actual |= view.bit();
    }
    ViewSet::from_unit_shared(actual, vectors).expect("unit viewset")
}

fn sparse_candidates(n: usize, masks: &[u8]) -> Vec<Option<ViewSet>> {
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mask = if i <= 1 { 0x0f } else { masks[i % masks.len()] };
        let seed = if i <= 1 {
            0
        } else {
            u64::try_from(i).unwrap().wrapping_mul(17) + 1
        };
        out.push(Some(unit_view(mask, seed)));
    }
    out
}

fn fused_scan(c: &mut Criterion) {
    let mut group = c.benchmark_group("fused-scan");
    let fuse = FuseParams::v1();
    let query = unit_view(0x0f, 0);
    for (label, n) in [("10k", 10_000usize), ("100k", 100_000)] {
        let candidates = sparse_candidates(n, &[0x0f, 0x07, 0x06]);
        group.bench_function(BenchmarkId::new("knn-fused", label), |b| {
            b.iter(|| {
                let filter = |_: usize| true;
                let cancel = || false;
                black_box(
                    knn_fused(&query, &candidates, 16, 58_982, &fuse, &filter, &cancel)
                        .expect("knn"),
                );
            });
        });
    }
    group.finish();
}

fn semantic_alt(c: &mut Criterion) {
    let mut group = c.benchmark_group("semantic-alt");
    let candidates = sparse_candidates(10_000, &[0x0f, 0x07, 0x06]);
    let eligible = |i: usize| i != 0;
    let phi = |i: usize| u16::try_from(1000 + i % 100).unwrap_or(0);
    let params = SemanticAltParams::v1();
    let fuse = FuseParams::v1();
    let enrich = EnrichParams::v1();
    let cancel = || false;
    group.bench_function(BenchmarkId::new("content-similar", "10k"), |b| {
        b.iter(|| {
            black_box(
                semantic_alternative(
                    0,
                    &candidates,
                    &eligible,
                    &phi,
                    &params,
                    &SIMILARITY_V2,
                    &fuse,
                    &enrich,
                    &cancel,
                )
                .expect("semantic alt"),
            );
        });
    });
    group.finish();
}

fn warm_rank(c: &mut Criterion) {
    let mut group = c.benchmark_group("warm-rank");
    group.sample_size(10);
    let candidates = sparse_candidates(10_000, &[0x0f, 0x07, 0x06]);
    let query = unit_view(0x0f, 0);
    let fuse = FuseParams::v1();
    let enrich = EnrichParams::v1();
    let params = RelatedV2Params::v2();
    let excluded = |_: usize| false;
    let cancel = || false;
    group.bench_function(BenchmarkId::new("related-v2", "10k"), |b| {
        b.iter(|| {
            let req = RelatedQuery {
                query_index: Some(0),
                query: &query,
                candidates: &candidates,
                excluded: &excluded,
                graph_order: &[],
                partial: false,
            };
            black_box(
                rank_related_v2(&req, &SIMILARITY_V2, &fuse, &enrich, &params, &cancel)
                    .expect("rank"),
            );
        });
    });
    group.finish();
}

criterion_group!(benches, fused_scan, semantic_alt, warm_rank);
criterion_main!(benches);
