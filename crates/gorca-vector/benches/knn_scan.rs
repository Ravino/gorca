// SPDX-License-Identifier: GPL-3.0-or-later
//! Caller-side v1 exact scan benchmark (ADR-0038 CD-B3): `ExactF32::knn` over 10k/100k
//! D=256 unit vectors with k=10, the R9 scan shape.
//!
//! Run: `cargo bench -p gorca-vector --bench knn_scan`. Conditions (load/governor) must be
//! recorded with the numbers; see `docs/reports/2026-12-23-asm-simd-engineer-block08b2.md`.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::unwrap_used,
    clippy::print_stdout
)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use gorca_vector::{ExactF32, ItemId, VectorIndex};

const DIM: usize = 256;

fn unit_vectors(n: usize, dim: usize) -> Vec<Vec<f32>> {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let mut v = Vec::with_capacity(dim);
        let mut norm = 0.0f64;
        for _ in 0..dim {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let x = ((state >> 40) as f32 / 16_777_216.0) - 0.5;
            v.push(x);
            norm += f64::from(x) * f64::from(x);
        }
        let inv = if norm > 0.0 {
            (1.0 / norm.sqrt()) as f32
        } else {
            0.0
        };
        for x in &mut v {
            *x *= inv;
        }
        out.push(v);
    }
    out
}

fn query(dim: usize) -> Vec<f32> {
    let mut q: Vec<f32> = (0..dim)
        .map(|j| f32::midpoint((j as f32 * 0.013).sin(), 1.0))
        .collect();
    let norm = q
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt();
    for x in &mut q {
        *x = (f64::from(*x) / norm) as f32;
    }
    q
}

fn v1_scan(c: &mut Criterion) {
    let mut group = c.benchmark_group("v1-scan");
    for n in [10_000usize, 100_000] {
        let vectors = unit_vectors(n, DIM);
        let mut index = ExactF32::new(DIM as u16);
        for (i, v) in vectors.iter().enumerate() {
            index.upsert_shared(ItemId(u32::try_from(i).unwrap()), v.clone().into());
        }
        let q = query(DIM);
        group.bench_with_input(BenchmarkId::new("exactf32-k10", n), &n, |b, _| {
            b.iter(|| black_box(index.knn(&q, 10, &|_| true)));
        });
    }
    group.finish();
}

criterion_group!(benches, v1_scan);
criterion_main!(benches);
