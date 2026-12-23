// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable against every implementation, per input size (ADR-0027 CD-B0, CD-B2).
//!
//! Run: `cargo bench -p gorca-cpu --bench kernels [-- <filter>]`. Conditions (load, governor)
//! must be recorded with the numbers; see docs/reports/adr-0027-impl.md.
#![allow(
    clippy::unwrap_used,
    clippy::print_stdout,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_lossless,
    clippy::float_cmp
)]

use std::hint::black_box;

use criterion::BatchSize;
use criterion::{BenchmarkId, Criterion, Throughput};
use gorca_cpu::specs::{
    COMMON_PREFIX, F32_AXPY, F32_DOT, F32_EXP, F32_GEMM_SMALL, F32_L2SQ, F32_MATVEC, F32_MATVEC_T,
    F32_SIGMOID, F32_SOFTMAX_MASKED, F32_TANH, F32_TOPK, UTF8_EXTEND, UTF8_SCALAR_COUNT,
};
use gorca_cpu::{Enabled, Impl, KernelSpec};

fn runnable<F: Copy>(spec: &KernelSpec<F>) -> Vec<(&'static str, F)> {
    let have = Enabled::detected();
    let mut v = vec![("portable", spec.portable)];
    v.extend(
        spec.impls
            .iter()
            .filter_map(|i: &Impl<F>| i.checked(have).map(|f| (i.name, f))),
    );
    v
}

fn ascii(n: usize) -> String {
    "the quick brown fox jumps over the lazy dog 0123456789 "
        .chars()
        .cycle()
        .take(n)
        .collect()
}

fn cyrillic(n: usize) -> String {
    "быстрая коричневая лиса прыгает через ленивую собаку "
        .chars()
        .cycle()
        .take(n)
        .collect()
}

const SIZES: [usize; 6] = [16, 64, 256, 1024, 4096, 65536];

fn scalar_count(c: &mut Criterion) {
    let mut g = c.benchmark_group("utf8-scalar-count");
    for (kind, mk) in [
        ("ascii", ascii as fn(usize) -> String),
        ("cyrillic", cyrillic),
    ] {
        for n in SIZES {
            let s = mk(n);
            g.throughput(Throughput::Bytes(s.len() as u64));
            for (name, f) in runnable(&UTF8_SCALAR_COUNT) {
                g.bench_with_input(BenchmarkId::new(format!("{kind}/{name}"), n), &s, |b, s| {
                    b.iter(|| f(black_box(s)));
                });
            }
        }
    }
    g.finish();
}

fn prefix(c: &mut Criterion) {
    let mut g = c.benchmark_group("common-prefix-chars");
    for n in SIZES {
        let a: Vec<char> = ascii(n).chars().collect();
        let mut b = a.clone();
        // The difference sits at the end: the worst case for the scan.
        if let Some(last) = b.last_mut() {
            *last = '#';
        }
        g.throughput(Throughput::Elements(n as u64));
        // The code gorca-core runs today (`zip` + `take_while`), the real "before".
        g.bench_with_input(
            BenchmarkId::new("naive", n),
            &(a.clone(), b.clone()),
            |bch, (a, b)| {
                bch.iter(|| {
                    black_box(a)
                        .iter()
                        .zip(black_box(b))
                        .take_while(|(x, y)| x == y)
                        .count()
                });
            },
        );
        for (name, f) in runnable(&COMMON_PREFIX) {
            g.bench_with_input(
                BenchmarkId::new(name, n),
                &(a.clone(), b.clone()),
                |bch, (a, b)| {
                    bch.iter(|| f(black_box(a), black_box(b)));
                },
            );
        }
    }
    g.finish();
}

fn extend(c: &mut Criterion) {
    let mut g = c.benchmark_group("utf8-extend-chars");
    for (kind, mk) in [
        ("ascii", ascii as fn(usize) -> String),
        ("cyrillic", cyrillic),
    ] {
        for n in SIZES {
            let s = mk(n);
            g.throughput(Throughput::Bytes(s.len() as u64));
            for (name, f) in runnable(&UTF8_EXTEND) {
                g.bench_with_input(BenchmarkId::new(format!("{kind}/{name}"), n), &s, |b, s| {
                    let mut v: Vec<char> = Vec::with_capacity(s.len());
                    b.iter(|| {
                        v.clear();
                        f(black_box(s), &mut v);
                        black_box(&v);
                    });
                });
            }
        }
    }
    g.finish();
}

/// CD-B3 model of `gorca-core` `leaf_diff` (typing echo in a rebuilt text node): decode the new
/// text to scalars, then find the common prefix with the old scalars. "before" is the code in
/// the tree before the kernels (`chars().collect()` + `zip().take_while()`), "after" is the
/// wrapper pair through the table.
fn leaf_diff_model(c: &mut Criterion) {
    let mut g = c.benchmark_group("leaf-diff-model");
    for n in [40usize, 200, 1000, 5000] {
        let old_s = ascii(n);
        let old: Vec<char> = old_s.chars().collect();
        // One character typed in the middle.
        let mut new_s = old_s.clone();
        new_s.insert(n / 2, 'x');
        g.bench_function(BenchmarkId::new("before", n), |b| {
            b.iter(|| {
                let new: Vec<char> = black_box(&new_s).chars().collect();
                old.iter().zip(&new).take_while(|(x, y)| x == y).count()
            });
        });
        g.bench_function(BenchmarkId::new("after", n), |b| {
            b.iter(|| {
                let new = gorca_cpu::text::utf8_to_chars(black_box(&new_s));
                gorca_cpu::text::common_prefix_chars(&old, &new)
            });
        });
    }
    g.finish();
}

/// CD-B0: the cost of going through the table into a `#[target_feature]` trampoline, against the
/// portable function inline, on an input too short to matter.
fn dispatch_overhead(c: &mut Criterion) {
    let mut g = c.benchmark_group("dispatch-overhead");
    let s = ascii(8);
    g.bench_function("inline-portable-8B", |b| {
        b.iter(|| gorca_cpu::specs::utf8_scalar_count_portable(black_box(&s)));
    });
    let f = gorca_cpu::kernels().utf8_scalar_count;
    g.bench_function("table-fn-pointer-8B", |b| b.iter(|| f(black_box(&s))));
    g.bench_function("text-wrapper-8B", |b| {
        b.iter(|| gorca_cpu::text::utf8_scalar_count(black_box(&s)));
    });
    g.finish();
}

fn f32_vec(n: usize, seed: u64) -> Vec<f32> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            ((s >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
        })
        .collect()
}

fn f32_dot_bench(c: &mut Criterion) {
    let mut g = c.benchmark_group("f32-dot-fast");
    for n in [32usize, 64, 256, 512, 1024, 4096] {
        let a = f32_vec(n, 1);
        let b = f32_vec(n, 2);
        g.throughput(Throughput::Elements(n as u64));
        for (name, f) in runnable(&F32_DOT) {
            g.bench_with_input(BenchmarkId::new(name, n), &(&a, &b), |bch, (a, b)| {
                bch.iter(|| f(black_box(a), black_box(b)));
            });
        }
        g.bench_with_input(BenchmarkId::new("wrapper", n), &(&a, &b), |bch, (a, b)| {
            bch.iter(|| gorca_cpu::vector::dot(black_box(a), black_box(b)));
        });
    }
    g.finish();
}

fn f32_axpy_bench(c: &mut Criterion) {
    let mut g = c.benchmark_group("f32-axpy");
    for n in [32usize, 64, 256, 1024, 4096] {
        let y = f32_vec(n, 3);
        let x = f32_vec(n, 4);
        g.throughput(Throughput::Elements(n as u64));
        for (name, f) in runnable(&F32_AXPY) {
            g.bench_function(BenchmarkId::new(name, n), |bch| {
                bch.iter_batched(
                    || y.clone(),
                    |mut y| {
                        f(black_box(&mut y), 0.75, black_box(&x));
                        black_box(y)
                    },
                    BatchSize::SmallInput,
                );
            });
        }
    }
    g.finish();
}

fn f32_matvec_bench(c: &mut Criterion) {
    let mut g = c.benchmark_group("f32-matvec");
    for (m, n) in [(32usize, 32usize), (64, 64), (64, 384), (8, 512), (1, 512)] {
        let a = f32_vec(m * n, (m * 1000 + n) as u64);
        let x = f32_vec(n, 7);
        let y = vec![0.0f32; m];
        g.throughput(Throughput::Elements((m * n) as u64));
        for (name, f) in runnable(&F32_MATVEC) {
            g.bench_function(BenchmarkId::new(format!("{name}/{m}x{n}"), 0), |bch| {
                bch.iter_batched(
                    || y.clone(),
                    |mut y| {
                        f(black_box(&a), black_box(&x), &mut y, m, n);
                        black_box(y)
                    },
                    BatchSize::SmallInput,
                );
            });
        }
        for (name, f) in runnable(&F32_MATVEC_T) {
            g.bench_function(BenchmarkId::new(format!("t/{name}/{m}x{n}"), 0), |bch| {
                bch.iter_batched(
                    || x.clone(),
                    |mut xout| {
                        f(black_box(&a), black_box(&y), &mut xout, m, n);
                        black_box(xout)
                    },
                    BatchSize::SmallInput,
                );
            });
        }
    }
    g.finish();
}

fn f32_gemm_bench(c: &mut Criterion) {
    let mut g = c.benchmark_group("f32-gemm-small");
    for (m, n, k) in [(16usize, 32usize, 64usize), (32, 32, 64), (64, 64, 64)] {
        let a = f32_vec(m * k, 11);
        let b = f32_vec(k * n, 12);
        let c0 = vec![0.0f32; m * n];
        g.throughput(Throughput::Elements((m * n * k) as u64));
        for (name, f) in runnable(&F32_GEMM_SMALL) {
            g.bench_function(BenchmarkId::new(name, format!("{m}x{n}x{k}")), |bch| {
                bch.iter_batched(
                    || c0.clone(),
                    |mut c| {
                        f(black_box(&a), black_box(&b), &mut c, m, n, k);
                        black_box(c)
                    },
                    BatchSize::SmallInput,
                );
            });
        }
    }
    g.finish();
}

fn f32_elem_bench(c: &mut Criterion) {
    for (spec, label) in [
        (&F32_EXP, "f32-exp"),
        (&F32_TANH, "f32-tanh"),
        (&F32_SIGMOID, "f32-sigmoid"),
    ] {
        let mut g = c.benchmark_group(label);
        for n in [32usize, 64, 256, 1024, 4096] {
            let v = f32_vec(n, 13);
            g.throughput(Throughput::Elements(n as u64));
            for (name, f) in runnable(spec) {
                g.bench_function(BenchmarkId::new(name, n), |bch| {
                    bch.iter_batched(
                        || v.clone(),
                        |mut w| {
                            f(black_box(&mut w));
                            black_box(w)
                        },
                        BatchSize::SmallInput,
                    );
                });
            }
        }
        g.finish();
    }
}

fn f32_softmax_bench(c: &mut Criterion) {
    let mut g = c.benchmark_group("f32-softmax-masked");
    for n in [32usize, 64, 256, 1024] {
        let v = f32_vec(n, 17);
        let mask = vec![true; n];
        g.throughput(Throughput::Elements(n as u64));
        for (name, f) in runnable(&F32_SOFTMAX_MASKED) {
            g.bench_function(BenchmarkId::new(name, n), |bch| {
                bch.iter_batched(
                    || v.clone(),
                    |mut w| {
                        f(black_box(&mut w), black_box(&mask));
                        black_box(w)
                    },
                    BatchSize::SmallInput,
                );
            });
        }
    }
    g.finish();
}

fn f32_topk_bench(c: &mut Criterion) {
    let mut g = c.benchmark_group("f32-topk");
    for n in [256usize, 1024, 10_000] {
        let v = f32_vec(n, 19);
        g.throughput(Throughput::Elements(n as u64));
        for (name, f) in runnable(&F32_TOPK) {
            g.bench_function(BenchmarkId::new(format!("{name}/k8"), n), |bch| {
                bch.iter_batched(
                    || vec![(0u32, 0.0f32); 8],
                    |mut out| {
                        black_box(f(black_box(&v), 8, black_box(&mut out)));
                    },
                    BatchSize::SmallInput,
                );
            });
        }
    }
    g.finish();
}

fn f32_l2sq_bench(c: &mut Criterion) {
    let mut g = c.benchmark_group("f32-l2sq");
    for n in [32usize, 64, 256, 1024, 4096] {
        let v = f32_vec(n, 23);
        g.throughput(Throughput::Elements(n as u64));
        for (name, f) in runnable(&F32_L2SQ) {
            g.bench_with_input(BenchmarkId::new(name, n), &v, |bch, v| {
                bch.iter(|| f(black_box(v)));
            });
        }
    }
    g.finish();
}

/// CD-B0 for an f32 kernel: inline portable vs the table fn pointer on a short input.
fn f32_dispatch_overhead(c: &mut Criterion) {
    let mut g = c.benchmark_group("dispatch-overhead-f32");
    let a = f32_vec(8, 29);
    let b = f32_vec(8, 31);
    g.bench_function("inline-portable-8f", |bch| {
        bch.iter(|| gorca_cpu::specs::dot_portable(black_box(&a), black_box(&b)));
    });
    let f = gorca_cpu::kernels().f32_dot_fast;
    g.bench_function("table-fn-pointer-8f", |bch| {
        bch.iter(|| f(black_box(&a), black_box(&b)));
    });
    g.finish();
}

/// CD-B3 model of a fused content scan: 10k and 100k vectors of dim 512, fast dot vs the
/// canonical portable dot (screening workload; results are rescored canonically by the wrapper).
fn fused_scan_model(c: &mut Criterion) {
    let mut g = c.benchmark_group("fused-scan-model");
    let dim = 512usize;
    for n in [10_000usize, 100_000] {
        // One query repeated against a contiguous store of n vectors.
        let store = f32_vec(n * dim, 37);
        let q = f32_vec(dim, 41);
        g.throughput(Throughput::Elements(n as u64));
        g.bench_function(BenchmarkId::new("portable", n), |bch| {
            bch.iter(|| {
                let mut best = f32::NEG_INFINITY;
                for v in store.chunks_exact(dim) {
                    let d = gorca_cpu::specs::dot_portable(black_box(v), black_box(&q));
                    if d > best {
                        best = d;
                    }
                }
                black_box(best)
            });
        });
        g.bench_function(BenchmarkId::new("fast-dot", n), |bch| {
            bch.iter(|| {
                let mut best = f32::NEG_INFINITY;
                for v in store.chunks_exact(dim) {
                    let d = gorca_cpu::vector::dot(black_box(v), black_box(&q));
                    if d > best {
                        best = d;
                    }
                }
                black_box(best)
            });
        });
    }
    g.finish();
}

fn main() {
    let mut c = Criterion::default().configure_from_args();
    scalar_count(&mut c);
    prefix(&mut c);
    extend(&mut c);
    leaf_diff_model(&mut c);
    dispatch_overhead(&mut c);
    f32_dot_bench(&mut c);
    f32_axpy_bench(&mut c);
    f32_matvec_bench(&mut c);
    f32_gemm_bench(&mut c);
    f32_elem_bench(&mut c);
    f32_softmax_bench(&mut c);
    f32_topk_bench(&mut c);
    f32_l2sq_bench(&mut c);
    f32_dispatch_overhead(&mut c);
    fused_scan_model(&mut c);
    c.final_summary();
}
