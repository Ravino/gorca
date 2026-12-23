// SPDX-License-Identifier: GPL-3.0-or-later
//! Golden/property/oracle tests for `gorca-vector` (ADR-0036 §3.8, R-9).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::*;

fn f32s(n: usize, seed: u64) -> Vec<f32> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(1);
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let v = ((x >> 40) as f32 / (1u32 << 24) as f32) - 0.5;
            v * 2.0
        })
        .collect()
}

#[test]
fn cosine_helpers_are_symmetric_bounded_and_zero_safe() {
    let a = f32s(32, 1);
    let b = f32s(32, 2);
    let c = cosine(&a, &a);
    assert!((c - 1.0).abs() < 1e-5, "self cosine {c}");
    let ab = cosine(&a, &b);
    let ba = cosine(&b, &a);
    assert_eq!(ab.to_bits(), ba.to_bits(), "symmetric bit-equal");
    assert!((-1.0..=1.0).contains(&ab), "{ab}");
    let zero = vec![0.0f32; 32];
    assert_eq!(cosine(&a, &zero), 0.0);
    assert_eq!(cosine(&zero, &zero), 0.0);
    assert!((dot(&[1.0, 2.0], &[3.0, 4.0]) - 11.0).abs() < 1e-6);
    assert_eq!(unit_arc(&zero).len(), 32);
    assert!(unit_arc(&a).iter().all(|x| x.is_finite()));
}

#[test]
fn exact_scan_matches_naive_oracle_with_filter_and_ties() {
    let dim = 16usize;
    let mut idx = ExactF32::new(dim as u16);
    let mut raw: Vec<(ItemId, Vec<f32>)> = Vec::new();
    for i in 0..40u32 {
        let v = if i % 7 == 0 {
            // Duplicate vector forces score ties at different ids.
            vec![1.0f32; dim]
        } else {
            f32s(dim, u64::from(i) + 3)
        };
        let id = ItemId(i);
        idx.upsert(id, &v);
        raw.push((id, v));
    }
    let q = f32s(dim, 99);
    for k in [0usize, 1, 5, 16, 40, 100] {
        let allow_even = |id: ItemId| id.0.is_multiple_of(2);
        let got = idx.knn(&q, k, &allow_even);
        let mut oracle: Vec<(ItemId, f32)> = raw
            .iter()
            .filter(|(id, _)| allow_even(*id))
            .map(|(id, v)| (*id, cosine(&q, v)))
            .collect();
        oracle.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        oracle.truncate(k);
        // ExactF32 stores f32-normalised vectors; compare against the same canonical reduction
        // through the index's own stored vectors (the naive oracle above normalises in f64).
        let expected: Vec<ItemId> = oracle.iter().map(|(id, _)| *id).collect();
        let got_ids: Vec<ItemId> = got.iter().map(|(id, _)| *id).collect();
        assert_eq!(got_ids.len(), expected.len());
        // Scores may differ in the last bits because storage is f32; ordering must match the
        // oracle order except where near-equal f32 rounding could swap. Across these fixtures
        // the order is identical.
        assert_eq!(got_ids, expected, "k={k}");
        for ((_, s), (id, _)) in got.iter().zip(&oracle) {
            let stored = idx.vector(*id).expect("stored");
            let mut dotv = 0.0f32;
            let qn = unit_arc(&q);
            for (a, b) in qn.iter().zip(stored.iter()) {
                dotv += a * b;
            }
            assert_eq!(s.to_bits(), dotv.to_bits());
        }
    }
}

#[test]
fn filter_runs_before_ranking_and_upsert_remove_semantics() {
    let mut idx = ExactF32::new(4);
    idx.upsert(ItemId(0), &[1.0, 0.0, 0.0, 0.0]);
    idx.upsert(ItemId(1), &[0.9, 0.1, 0.0, 0.0]);
    idx.upsert(ItemId(2), &[0.0, 1.0, 0.0, 0.0]);
    assert_eq!(idx.len(), 3);
    assert_eq!(idx.dim(), 4);
    let only_nonzero_y = |id: ItemId| id == ItemId(2);
    let got = idx.knn(&[1.0, 0.0, 0.0, 0.0], 5, &only_nonzero_y);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, ItemId(2));
    assert!(got[0].1.abs() < 1e-6);
    // Filter before ranking means the closest item (id 0) is skipped even for k=1.
    let none = |_: ItemId| false;
    assert!(idx.knn(&[1.0, 0.0, 0.0, 0.0], 5, &none).is_empty());
    // Wrong dimension ignores without panic.
    idx.upsert(ItemId(9), &[1.0]);
    assert!(!idx.contains(ItemId(9)));
    assert!(idx.knn(&[1.0], 5, &|_| true).is_empty());
    idx.remove(ItemId(0));
    assert_eq!(idx.len(), 2);
    idx.upsert(ItemId(2), &[1.0, 0.0, 0.0, 0.0]);
    assert_eq!(idx.len(), 2);
    assert_eq!(idx.knn(&[1.0, 0.0, 0.0, 0.0], 1, &|_| true)[0].0, ItemId(2));
    idx.clear();
    assert!(idx.is_empty());
}

#[test]
fn shared_unit_insert_matches_canonical_index_and_zero_vector_is_safe() {
    let a: Arc<[f32]> = unit_arc(&[3.0, 4.0]);
    let mut shared = ExactF32::new(2);
    shared.upsert_shared(ItemId(7), Arc::clone(&a));
    let mut copied = ExactF32::new(2);
    copied.upsert(ItemId(7), &[3.0, 4.0]);
    let q = [4.0, 3.0];
    let s1 = shared.knn(&q, 4, &|_| true);
    let s2 = copied.knn(&q, 4, &|_| true);
    assert_eq!(s1.len(), 1);
    assert_eq!(s1[0].0, ItemId(7));
    assert_eq!(s1[0].1.to_bits(), s2[0].1.to_bits());
    assert!((s1[0].1 - cosine(&q, &a)).abs() < 1e-5);
    shared.upsert_shared(ItemId(8), Arc::from(vec![0.0f32; 2]));
    let got = shared.knn(&q, 2, &|_| true);
    assert_eq!(got.len(), 2);
    assert_eq!(got[1].0, ItemId(8));
    assert_eq!(got[1].1, 0.0);
    shared.upsert_shared(ItemId(9), Arc::from(vec![1.0f32; 3]));
    assert!(!shared.contains(ItemId(9)));
}

#[test]
fn results_are_deterministic_across_runs_threads_and_insertion_orders() {
    let dim = 24usize;
    let mut a = ExactF32::new(dim as u16);
    let mut b = ExactF32::new(dim as u16);
    let vectors: Vec<(ItemId, Vec<f32>)> = (0..30u32)
        .map(|i| (ItemId(i), f32s(dim, 100 + u64::from(i))))
        .collect();
    for (id, v) in &vectors {
        a.upsert(*id, v);
    }
    for (id, v) in vectors.iter().rev() {
        b.upsert(*id, v);
    }
    let q = f32s(dim, 500);
    let ra = a.knn(&q, 10, &|_| true);
    let rb = b.knn(&q, 10, &|_| true);
    assert_eq!(ra, rb);
    let handle = std::thread::spawn(move || {
        let mut c = ExactF32::new(dim as u16);
        for (id, v) in &vectors {
            c.upsert(*id, v);
        }
        c.knn(&q, 10, &|_| true)
    });
    assert_eq!(ra, handle.join().expect("thread"));
}

#[test]
fn batched_topk_matches_full_sort_scores_bits_ties_and_filters() {
    let dim = 256usize;
    let n = 137u32;
    let mut idx = ExactF32::new(dim as u16);
    let shared: Arc<[f32]> = unit_arc(&f32s(dim, 7));
    // Insert in a scrambled order with shared vectors so equal scores exercise tie ordering.
    for step in 0..n {
        let raw_id = step.wrapping_mul(37) % n;
        let id = ItemId(raw_id);
        let vector: Arc<[f32]> = if raw_id.is_multiple_of(13) {
            Arc::clone(&shared)
        } else {
            unit_arc(&f32s(dim, u64::from(raw_id) + 100))
        };
        idx.upsert_shared(id, vector);
    }
    let q = f32s(dim, 555);
    let qn = unit_arc(&q);
    let filters: [&dyn Fn(ItemId) -> bool; 4] = [
        &|_| true,
        &|id| id.0.is_multiple_of(2),
        &|id| id.0 % 5 != 0 && id.0 != 77,
        &|id| matches!(id.0 % 9, 1 | 2 | 3 | 7),
    ];
    for filter in filters {
        for k in [0usize, 1, 4, 5, 10, 16, 17, 64, n as usize, n as usize + 10] {
            let mut expected: Vec<(ItemId, f32)> = (0..n)
                .map(ItemId)
                .filter(|&id| filter(id))
                .map(|id| {
                    let v = idx.vector(id).expect("stored");
                    let mut sum = 0.0f32;
                    for i in 0..dim {
                        sum += qn[i] * v[i];
                    }
                    (id, sum)
                })
                .collect();
            expected.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            expected.truncate(k);
            let got = idx.knn(&q, k, filter);
            assert_eq!(got.len(), expected.len(), "k={k}");
            for (g, e) in got.iter().zip(&expected) {
                assert_eq!(g.0, e.0, "tie order k={k}");
                assert_eq!(g.1.to_bits(), e.1.to_bits(), "canonical bits k={k}");
            }
        }
    }
    let cancelled = AtomicBool::new(true);
    assert!(
        idx.knn_cancelled(&q, 10, &|_| true, Some(&cancelled))
            .is_none()
    );
    let live = AtomicBool::new(false);
    assert_eq!(
        idx.knn_cancelled(&q, 10, &|_| true, Some(&live))
            .expect("not cancelled"),
        idx.knn(&q, 10, &|_| true)
    );
}

#[test]
fn screened_scan_and_free_wrapper_match_canonical_with_near_ties() {
    // Dimensions above MIN_SCAN exercise the blocked-SoA screening path when an accelerated
    // matvec-t is resolved; the same assertions hold on the canonical path under
    // GORCA_CPU_DISABLE=all. Near-tie candidates cluster at cosine ~1 so the screening band
    // must retain them and the canonical rescore fixes exact scores and tie order.
    for dim in [128usize, 256, 512] {
        let n = 173u32;
        let q = f32s(dim, 900 + dim as u64);
        let qn = unit_arc(&q);
        let mut idx = ExactF32::new(dim as u16);
        let mut raw: Vec<(ItemId, Vec<f32>)> = Vec::new();
        for id in 0..n {
            let mut v = if id < 40 {
                // Near-identical candidates: q plus tiny per-id noise.
                let noise = f32s(dim, 2000 + u64::from(id));
                q.iter().zip(noise).map(|(&a, b)| a + b * 1e-3).collect()
            } else if id % 17 == 0 {
                q.clone()
            } else {
                f32s(dim, 3000 + u64::from(id))
            };
            if id == 73 {
                // Exact duplicate of candidate 0 forces a score tie across ids.
                v = raw[0].1.clone();
            }
            let stored: Arc<[f32]> = unit_arc(&v);
            idx.upsert_shared(ItemId(id), Arc::clone(&stored));
            raw.push((ItemId(id), v));
        }
        let filters: [&dyn Fn(ItemId) -> bool; 3] =
            [&|_| true, &|id| id.0.is_multiple_of(2), &|id| {
                id.0 % 5 != 0 && id.0 != 77
            }];
        for k in [1usize, 10, 30] {
            for filter in filters {
                let mut expected: Vec<(ItemId, f32)> = (0..n)
                    .map(ItemId)
                    .filter(|&id| filter(id))
                    .map(|id| {
                        let stored = idx.vector(id).expect("stored");
                        let mut sum = 0.0f32;
                        for i in 0..dim {
                            sum += qn[i] * stored[i];
                        }
                        (id, sum)
                    })
                    .collect();
                expected.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                expected.truncate(k);
                for got in [idx.knn(&q, k, filter), idx.knn_screen_exact(&q, k, filter)] {
                    assert_eq!(got.len(), expected.len(), "dim={dim} k={k}");
                    for (g, e) in got.iter().zip(&expected) {
                        assert_eq!(g.0, e.0, "tie order dim={dim} k={k}");
                        assert_eq!(
                            g.1.to_bits(),
                            e.1.to_bits(),
                            "canonical bits dim={dim} k={k}"
                        );
                    }
                }
                // Free screening wrapper over plain candidate slices: canonical normalisation
                // and scalar dot, same filter/k, bit-identical.
                let candidates: Vec<(ItemId, &[f32])> = raw
                    .iter()
                    .map(|(id, vector)| (*id, vector.as_slice()))
                    .collect();
                let free_q = unit_small(&q);
                let mut free_expected: Vec<(ItemId, f32)> = raw
                    .iter()
                    .filter(|(id, _)| filter(*id))
                    .map(|(id, vector)| {
                        let cn = unit_small(vector);
                        let common = free_q.len().min(cn.len());
                        let mut sum = 0.0f32;
                        for i in 0..common {
                            sum += free_q[i] * cn[i];
                        }
                        (*id, sum)
                    })
                    .collect();
                free_expected.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                free_expected.truncate(k);
                let free_got = knn_screen_exact(&q, &candidates, k, filter);
                assert_eq!(free_got.len(), free_expected.len(), "free dim={dim} k={k}");
                for (g, e) in free_got.iter().zip(&free_expected) {
                    assert_eq!(g.0, e.0, "free tie order dim={dim} k={k}");
                    assert_eq!(
                        g.1.to_bits(),
                        e.1.to_bits(),
                        "free canonical bits dim={dim} k={k}"
                    );
                }
            }
        }
    }
}

#[test]
#[ignore = "CD-T8 10^5 screening fuzz (run with --release --ignored)"]
fn screening_fuzz_100k_cases_match_canonical() {
    // Free exact-preserving wrapper: 10^5 cases with clustered near-ties and duplicates.
    let dim = 32usize;
    let n = 24usize;
    let q0 = f32s(dim, 4242);
    let mut raw: Vec<(ItemId, Vec<f32>)> = Vec::new();
    for i in 0..n {
        let v = if i < 12 {
            let noise = f32s(dim, 100 + i as u64);
            q0.iter().zip(noise).map(|(&a, b)| a + b * 0.02).collect()
        } else if i % 5 == 0 {
            q0.clone()
        } else {
            f32s(dim, 200 + i as u64)
        };
        raw.push((ItemId(u32::try_from(i).unwrap()), v));
    }
    let candidates: Vec<(ItemId, &[f32])> = raw.iter().map(|(id, v)| (*id, v.as_slice())).collect();
    let mut state = 0xfeed_face_dead_beefu64;
    for case in 0..100_000u64 {
        let mut s = state;
        let q: Vec<f32> = q0
            .iter()
            .map(|&x| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                let r = ((s >> 40) as f32 / 16_777_216.0) - 0.5;
                x + 0.02 * r
            })
            .collect();
        state = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let k = 1 + usize::try_from(case % 9).unwrap();
        let bits = state | 1;
        let filt = |id: ItemId| (bits >> (id.0 % 64)) & 1 == 1;
        let free_q = unit_small(&q);
        let mut expected: Vec<(ItemId, f32)> = raw
            .iter()
            .filter(|(id, _)| filt(*id))
            .map(|(id, v)| {
                let cn = unit_small(v);
                let common = free_q.len().min(cn.len());
                let mut sum = 0.0f32;
                for j in 0..common {
                    sum += free_q[j] * cn[j];
                }
                (*id, sum)
            })
            .collect();
        expected.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        expected.truncate(k);
        let got = knn_screen_exact(&q, &candidates, k, &filt);
        assert_eq!(got.len(), expected.len(), "free case {case}");
        for (g, e) in got.iter().zip(&expected) {
            assert_eq!(g.0, e.0, "free case {case}");
            assert_eq!(g.1.to_bits(), e.1.to_bits(), "free case {case}");
        }
    }
    // ExactF32 blocked-SoA screening: 10^5 cases at D=128 above MIN_SCAN.
    let dim = 128usize;
    let n = 24u32;
    let q0 = f32s(dim, 9999);
    let mut idx = ExactF32::new(dim as u16);
    let mut stored: Vec<(ItemId, Arc<[f32]>)> = Vec::new();
    for i in 0..n {
        let v = if i < 12 {
            let noise = f32s(dim, 500 + u64::from(i));
            q0.iter().zip(noise).map(|(&a, b)| a + b * 0.02).collect()
        } else if i % 5 == 0 {
            q0.clone()
        } else {
            f32s(dim, 700 + u64::from(i))
        };
        let vector: Arc<[f32]> = unit_arc(&v);
        idx.upsert_shared(ItemId(i), Arc::clone(&vector));
        stored.push((ItemId(i), vector));
    }
    let mut state = 0x0bad_f00d_cafe_babeu64;
    for case in 0..100_000u64 {
        let mut s = state;
        let q: Vec<f32> = q0
            .iter()
            .map(|&x| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                let r = ((s >> 40) as f32 / 16_777_216.0) - 0.5;
                x + 0.02 * r
            })
            .collect();
        state = s
            .wrapping_mul(2_862_933_555_777_941_757)
            .wrapping_add(3_037_000_493);
        let k = 1 + usize::try_from(case % 9).unwrap();
        let bits = state | 1;
        let filt = |id: ItemId| (bits >> (id.0 % 64)) & 1 == 1;
        let qn = unit_small(&q);
        let mut expected: Vec<(ItemId, f32)> = stored
            .iter()
            .filter(|(id, _)| filt(*id))
            .map(|(id, vector)| {
                let mut sum = 0.0f32;
                for j in 0..dim {
                    sum += qn[j] * vector[j];
                }
                (*id, sum)
            })
            .collect();
        expected.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        expected.truncate(k);
        for got in [idx.knn(&q, k, &filt), idx.knn_screen_exact(&q, k, &filt)] {
            assert_eq!(got.len(), expected.len(), "exact case {case}");
            for (g, e) in got.iter().zip(&expected) {
                assert_eq!(g.0, e.0, "exact case {case}");
                assert_eq!(g.1.to_bits(), e.1.to_bits(), "exact case {case}");
            }
        }
    }
}
