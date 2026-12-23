// SPDX-License-Identifier: GPL-3.0-or-later
//! Public API and disable-profile integration tests (ADR-0038 sections 2.3, 2.7, 2.8).
//!
//! - `profile_invariants_hold` runs under every CI job of the matrix (`GORCA_CPU_DISABLE` unset,
//!   `all`, `avx2`, `avx2,fma`, `avx2,fma,sse4.1`) and asserts that the resolved choices respect
//!   the disable list and pin the portable path under `all`/`portable`.
//! - Each intermediate tier is exercised by resolving with a narrowed `Enabled` set (safe:
//!   `Enabled::restrict` only removes detected features), so the SSE4.1/AVX/AVX2 fallbacks run
//!   even when the host selects AVX2+FMA.
//! - The canonical profile (portable scalar dot and the deterministic elementary functions) is
//!   independent of the disable list: the byte stream hashed here is the same in every CI job
//!   (CD-T9).

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_lossless,
    clippy::float_cmp
)] // test fixtures and exact bit checks
use gorca_cpu::specs::{
    F32_AXPY, F32_DOT, F32_EXP, F32_GEMM_SMALL, F32_L2SQ, F32_MATVEC, F32_MATVEC_T, F32_SIGMOID,
    F32_SOFTMAX_MASKED, F32_TANH, F32_TOPK,
};
use gorca_cpu::{
    AlignedF32, DisableList, Enabled, Feature, FeatureSet, KernelSpec, active, elem, matrix, topk,
    vector,
};

fn ramped(n: usize, seed: u64) -> Vec<f32> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            ((s >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
        })
        .collect()
}

#[test]
fn profile_invariants_hold() {
    let a = active();
    let infos = gorca_cpu::kernel_infos();
    assert_eq!(a.choices.len(), infos.len());
    let env = std::env::var("GORCA_CPU_DISABLE").unwrap_or_default();
    let list = DisableList::parse(&env);
    for c in &a.choices {
        assert!(
            c.requires.is_subset_of(a.enabled.set()),
            "{} chose {} requiring features outside the enabled set",
            c.kernel,
            c.name
        );
        assert!(
            !c.requires
                .iter()
                .any(|f| a.disabled.features.contains(f) || list.features.contains(f)),
            "{} chose {} despite a disabled feature",
            c.kernel,
            c.name
        );
        let info = infos
            .iter()
            .find(|k| k.id == c.kernel)
            .expect("kernel info");
        let expected = info
            .impls
            .iter()
            .find(|(_, r)| r.is_subset_of(a.enabled.set()))
            .map_or("portable", |(n, _)| *n);
        assert_eq!(c.name, expected, "{} resolution", c.kernel);
    }
    if env
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .any(|t| t.eq_ignore_ascii_case("all") || t.eq_ignore_ascii_case("portable"))
    {
        assert!(a.all_portable(), "GORCA_CPU_DISABLE=all must run portable");
    }
    if env
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .any(|t| t.eq_ignore_ascii_case("avx2"))
    {
        let dot = a.choice("f32-dot-fast").expect("dot choice");
        assert!(
            dot.name != "avx2_fma" && dot.name != "avx2",
            "avx2 disabled but chose {}",
            dot.name
        );
    }
    // Diagnostics list every kernel with its class.
    let text = a.describe();
    for k in &infos {
        assert!(
            text.contains(&format!("kernel {}: ", k.id)),
            "missing {} in describe",
            k.id
        );
    }
    assert!(text.contains("[exact]"));
    assert!(text.contains("bounded("));
    assert!(text.contains("[exact-order]"));
}

fn masks() -> Vec<(&'static str, FeatureSet)> {
    vec![
        ("all-detected", Enabled::detected().set()),
        (
            "sse41-only",
            Enabled::detected()
                .restrict(FeatureSet::of(&[Feature::Sse41]))
                .set(),
        ),
        (
            "up-to-avx",
            Enabled::detected()
                .restrict(FeatureSet::of(&[Feature::Avx]))
                .set(),
        ),
        (
            "up-to-avx2",
            Enabled::detected()
                .restrict(FeatureSet::of(&[Feature::Avx, Feature::Avx2]))
                .set(),
        ),
        (
            "up-to-avx2-fma",
            Enabled::detected()
                .restrict(FeatureSet::of(&[Feature::Avx, Feature::Avx2, Feature::Fma]))
                .set(),
        ),
        ("none", FeatureSet::EMPTY),
    ]
}

fn assert_bound<F: Copy>(
    spec: &KernelSpec<F>,
    label: &str,
    input: impl Fn() -> Vec<f64>,
    got: impl Fn() -> Vec<f32>,
) {
    let want = input();
    let g = got();
    for (i, (&w, &v)) in want.iter().zip(&g).enumerate() {
        assert!(
            spec.class.within_bound(w, v),
            "{label}: [{i}] got {v:e} oracle {w:e}"
        );
    }
}

#[test]
fn every_tier_matches_the_portable_specification() {
    let a = ramped(1024, 5);
    let b = ramped(1024, 9);
    let m = 16usize;
    let n = 33usize;
    let k = 12usize;
    let mat = ramped(m * n, 3);
    let mat_b = ramped(k * n, 4);
    let mat_a = ramped(m * k, 6);
    for (label, mask) in masks() {
        let en = Enabled::detected().restrict(mask);
        let (dot, c) = F32_DOT.resolve(en);
        assert!(c.requires.is_subset_of(mask), "{label}: dot {}", c.name);
        let oracle = a
            .iter()
            .zip(&b)
            .map(|(&x, &y)| f64::from(x) * f64::from(y))
            .sum::<f64>();
        assert_bound(
            &F32_DOT,
            &format!("{label}/dot/{}", c.name),
            || vec![oracle],
            || vec![dot(&a, &b)],
        );

        let (axpy, c) = F32_AXPY.resolve(en);
        assert!(c.requires.is_subset_of(mask), "{label}: axpy {}", c.name);
        let mut y = a.clone();
        axpy(&mut y, 0.5, &b);
        let want: Vec<f64> = (0..a.len())
            .map(|i| f64::from(a[i]) + 0.5 * f64::from(b[i]))
            .collect();
        assert_bound(
            &F32_AXPY,
            &format!("{label}/axpy/{}", c.name),
            || want.clone(),
            || y.clone(),
        );

        let (mv, c) = F32_MATVEC.resolve(en);
        assert!(c.requires.is_subset_of(mask), "{label}: matvec {}", c.name);
        let mut out = vec![0.0f32; m];
        mv(&mat, &a[..n], &mut out, m, n);
        let want: Vec<f64> = (0..m)
            .map(|i| {
                (0..n)
                    .map(|j| f64::from(mat[i * n + j]) * f64::from(a[j]))
                    .sum::<f64>()
            })
            .collect();
        assert_bound(
            &F32_MATVEC,
            &format!("{label}/matvec/{}", c.name),
            || want.clone(),
            || out.clone(),
        );

        let (mvt, c) = F32_MATVEC_T.resolve(en);
        assert!(
            c.requires.is_subset_of(mask),
            "{label}: matvec_t {}",
            c.name
        );
        let mut out = vec![0.0f32; n];
        mvt(&mat, &a[..m], &mut out, m, n);
        let want: Vec<f64> = (0..n)
            .map(|j| {
                (0..m)
                    .map(|i| f64::from(mat[i * n + j]) * f64::from(a[i]))
                    .sum::<f64>()
            })
            .collect();
        assert_bound(
            &F32_MATVEC_T,
            &format!("{label}/matvec_t/{}", c.name),
            || want.clone(),
            || out.clone(),
        );

        let (gemm, c) = F32_GEMM_SMALL.resolve(en);
        assert!(c.requires.is_subset_of(mask), "{label}: gemm {}", c.name);
        let mut out = vec![0.0f32; m * n];
        gemm(&mat_a, &mat_b, &mut out, m, n, k);
        let want: Vec<f64> = (0..m * n)
            .map(|idx| {
                let (i, j) = (idx / n, idx % n);
                (0..k)
                    .map(|p| f64::from(mat_a[i * k + p]) * f64::from(mat_b[p * n + j]))
                    .sum::<f64>()
            })
            .collect();
        assert_bound(
            &F32_GEMM_SMALL,
            &format!("{label}/gemm/{}", c.name),
            || want.clone(),
            || out.clone(),
        );

        let base: Vec<f32> = (0..200).map(|i| i as f32 * 0.1 - 10.0).collect();
        for (spec, module_name, oracle) in [
            (&F32_EXP, "exp", f64::exp as fn(f64) -> f64),
            (&F32_TANH, "tanh", f64::tanh as fn(f64) -> f64),
            (
                &F32_SIGMOID,
                "sigmoid",
                (|v: f64| 1.0 / (1.0 + (-v).exp())) as fn(f64) -> f64,
            ),
        ] {
            let (f, c) = spec.resolve(en);
            assert!(
                c.requires.is_subset_of(mask),
                "{label}: {module_name} {}",
                c.name
            );
            let mut v = base.clone();
            f(&mut v);
            let want: Vec<f64> = base.iter().map(|&x| oracle(f64::from(x))).collect();
            assert_bound(
                spec,
                &format!("{label}/{module_name}/{}", c.name),
                || want.clone(),
                || v.clone(),
            );
        }

        let (sm, c) = F32_SOFTMAX_MASKED.resolve(en);
        assert!(c.requires.is_subset_of(mask), "{label}: softmax {}", c.name);
        let mut scores = base.clone();
        let keep = vec![true; scores.len()];
        sm(&mut scores, &keep);
        let sum: f32 = scores.iter().sum();
        assert!((sum - 1.0).abs() < 1e-4, "{label}: softmax sum {sum}");

        let (tk, c) = F32_TOPK.resolve(en);
        assert!(c.requires.is_subset_of(mask), "{label}: topk {}", c.name);
        let mut out = vec![(u32::MAX, f32::NAN); 8];
        let count = tk(&base, 8, &mut out);
        assert_eq!(count, 8);
        let mut want = base
            .iter()
            .enumerate()
            .map(|(i, &s)| (i as u32, s))
            .collect::<Vec<_>>();
        want.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap().then(x.0.cmp(&y.0)));
        want.truncate(8);
        assert_eq!(&out[..], &want[..], "{label}: topk/{}", c.name);

        let (l2, c) = F32_L2SQ.resolve(en);
        assert!(c.requires.is_subset_of(mask), "{label}: l2sq {}", c.name);
        let got = l2(&base);
        let want: f64 = base.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        assert!(
            (got - want).abs() < 1e-6,
            "{label}: l2sq/{} {got} vs {want}",
            c.name
        );
    }
}

#[test]
fn public_modules_work_for_a_consumer() {
    let a = ramped(256, 21);
    let b = ramped(256, 22);
    let aligned = AlignedF32::from_slice(&a);
    assert!(aligned.is_aligned());
    assert!(vector::dot(&aligned, &b).is_finite());
    let mut y = a.clone();
    vector::axpy(&mut y, 0.25, &b);
    assert!(vector::l2sq(&y) > 0.0);
    assert!((vector::cosine_fast(&a, &a) - 1.0).abs() < 1e-4);

    let mat: Vec<f32> = (0..12 * 32).map(|i| (i % 17) as f32 / 17.0 - 0.5).collect();
    let mut mv = vec![0.0f32; 12];
    matrix::matvec(&mat, &a[..32], &mut mv, 12, 32);
    let mut mt = vec![0.0f32; 32];
    matrix::matvec_t(&mat, &mv, &mut mt, 12, 32);
    assert!(mt.iter().all(|v| v.is_finite()));
    let a2: Vec<f32> = (0..12 * 8).map(|i| (i % 13) as f32 / 13.0 - 0.5).collect();
    let b2: Vec<f32> = (0..8 * 10).map(|i| (i % 11) as f32 / 11.0 - 0.5).collect();
    let mut c = vec![0.0f32; 120];
    matrix::gemm_small(&a2, &b2, &mut c, 12, 10, 8);
    assert!(c.iter().all(|v| v.is_finite()));

    assert!((elem::exp(1.0) - std::f32::consts::E).abs() < 1e-6);
    assert!((elem::tanh(1.0) - 0.761_594_2).abs() < 1e-6);
    assert!((elem::sigmoid(1.0) - 0.731_058_6).abs() < 1e-6);
    let mut v: Vec<f32> = (0..64).map(|i| i as f32 * 0.1 - 3.0).collect();
    elem::exp_slice(&mut v);
    assert!(v.iter().all(|x| x.is_finite() && *x > 0.0));
    let mut v: Vec<f32> = (0..64).map(|i| i as f32 * 0.1 - 3.0).collect();
    elem::tanh_slice(&mut v);
    assert!(v.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
    let mut v: Vec<f32> = (0..64).map(|i| i as f32 * 0.1 - 3.0).collect();
    elem::sigmoid_slice(&mut v);
    assert!(v.iter().all(|x| (0.0..=1.0).contains(x)));
    let mut s: Vec<f32> = (0..64).map(|i| i as f32 * 0.05).collect();
    let mask: Vec<bool> = (0..64).map(|i| i % 3 != 0).collect();
    elem::softmax_masked(&mut s, &mask);
    assert!((s.iter().sum::<f32>() - 1.0).abs() < 1e-4);

    let scores: Vec<f32> = (0..300).map(|i| ((i * 37) % 101) as f32).collect();
    let mut out = vec![(0u32, 0.0f32); 10];
    let count = topk::topk(&scores, 10, &mut out);
    assert_eq!(count, 10);
    assert!(
        out.windows(2)
            .all(|w| w[0].1 > w[1].1 || (w[0].1 == w[1].1 && w[0].0 < w[1].0))
    );
}

#[test]
fn canonical_profile_bytes_are_independent_of_disable_list() {
    // Canonical scalar dot + deterministic elementary functions over a fixed fixture. Every
    // CI job of the matrix asserts the same digest (CD-T9: checkpoints built on the canonical
    // profile are byte-identical across hosts and GORCA_CPU_DISABLE profiles).
    let a: Vec<f32> = (0..257)
        .map(|i| ((i * 29) % 97) as f32 / 97.0 - 0.5)
        .collect();
    let b: Vec<f32> = (0..257)
        .map(|i| ((i * 41) % 89) as f32 / 89.0 - 0.5)
        .collect();
    let d = gorca_cpu::specs::dot_portable(&a, &b);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&d.to_bits().to_le_bytes());
    for i in 0..200 {
        let x = i as f32 * 0.07 - 7.0;
        bytes.extend_from_slice(&elem::exp(x).to_bits().to_le_bytes());
        bytes.extend_from_slice(&elem::tanh(x).to_bits().to_le_bytes());
        bytes.extend_from_slice(&elem::sigmoid(x).to_bits().to_le_bytes());
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in &bytes {
        h ^= u64::from(*byte);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    // Same value in every disable profile (computed from the canonical functions only).
    assert_eq!(h, 0xe924_14c1_1763_0dfb);
}
