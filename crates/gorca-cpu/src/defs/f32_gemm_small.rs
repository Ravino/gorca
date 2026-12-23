// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-gemm-small`: small dense matrix multiply `C = A * B` (ADR-0038 section 2.2).
//!
//! `a` is `m x k` row-major, `b` is `k x n` row-major, `c` is `m x n` row-major; for small
//! shapes (`m, n, k <= 64`, batch projection/training). Portable specification:
//! `c[i*n + j] = sum_p a[i*k + p] * b[p*n + j]` in fixed ascending `p` order. `Bounded`
//! (domain entries `|.| <= 1`: within `max_ulp * ulp(oracle)` or `max_abs`). A dimension
//! mismatch fails closed and leaves `c` untouched.
//!
//! ADR-0038 Q-C5 defers `f32-gemm-small` unless the 0.8b3 profile shows batch cost; it is
//! implemented here so the profile can measure it, and its implementations are admitted only
//! if the CD-B2 gate holds.

use crate::Impl;
use crate::class::KernelClass;
use crate::kernel_spec;

#[must_use]
pub(crate) fn gemm_ok(a: &[f32], b: &[f32], c: &[f32], m: usize, n: usize, k: usize) -> bool {
    a.len() >= m.saturating_mul(k)
        && b.len() >= k.saturating_mul(n)
        && c.len() >= m.saturating_mul(n)
}

/// Specification: fixed ascending `p` accumulation for every output element.
pub fn gemm_small_portable(a: &[f32], b: &[f32], c: &mut [f32], m: usize, n: usize, k: usize) {
    if !gemm_ok(a, b, c, m, n, k) {
        return;
    }
    for i in 0..m {
        for j in 0..n {
            let mut sum = 0.0f32;
            for p in 0..k {
                sum += a[i * k + p] * b[p * n + j];
            }
            c[i * n + j] = sum;
        }
    }
}

/// Shared tier-2 body: 8 output columns per step, `p` outer in ascending order.
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn gemm_small_body_wide(
    a: &[f32],
    b: &[f32],
    c: &mut [f32],
    m: usize,
    n: usize,
    k: usize,
) {
    if !gemm_ok(a, b, c, m, n, k) {
        return;
    }
    for i in 0..m {
        let crow = &mut c[i * n..(i + 1) * n];
        for v in crow.iter_mut() {
            *v = 0.0;
        }
        let (cv, cr) = crow.as_chunks_mut::<8>();
        for p in 0..k {
            let aip = a[i * k + p];
            let brow = &b[p * n..(p + 1) * n];
            let (bv, br) = brow.as_chunks::<8>();
            for (c8, b8) in cv.iter_mut().zip(bv) {
                for j in 0..8 {
                    c8[j] += aip * b8[j];
                }
            }
            for (cj, bj) in cr.iter_mut().zip(br) {
                *cj += aip * *bj;
            }
        }
    }
}

type GemmFn = fn(&[f32], &[f32], &mut [f32], usize, usize, usize);

kernel_spec!(pub static SPEC: GemmFn = {
    id: "f32-gemm-small",
    portable: gemm_small_portable,
    min_len: 256,
    class: KernelClass::Bounded { max_ulp: 64, max_abs: 1e-3 },
    impls: IMPLS,
});

#[cfg(target_arch = "x86_64")]
const IMPLS: &[Impl<GemmFn>] = &[
    crate::arch::f32_gemm_x86::gemm_avx2_fma::IMPL,
    crate::arch::f32_gemm_x86::gemm_avx2::IMPL,
    crate::arch::f32_gemm_x86::gemm_avx::IMPL,
    crate::arch::f32_gemm_x86::gemm_sse41::IMPL,
];
#[cfg(target_arch = "aarch64")]
const IMPLS: &[Impl<GemmFn>] = &[crate::arch::neon_f32::gemm_small_neon::IMPL];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const IMPLS: &[Impl<GemmFn>] = &[];

#[cfg(test)]
mod tests {
    #![allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_lossless,
        clippy::float_cmp
    )] // test fixtures and exact bit checks
    use super::*;
    use crate::defs::testutil::runnable;
    use proptest::prelude::*;

    fn oracle(a: &[f32], b: &[f32], m: usize, n: usize, k: usize) -> Vec<f64> {
        let mut out = vec![0.0f64; m * n];
        for i in 0..m {
            for j in 0..n {
                let mut s = 0.0f64;
                for p in 0..k {
                    s += f64::from(a[i * k + p]) * f64::from(b[p * n + j]);
                }
                out[i * n + j] = s;
            }
        }
        out
    }

    fn check(a: &[f32], b: &[f32], c0: &[f32], m: usize, n: usize, k: usize) {
        let want = oracle(a, b, m, n, k);
        for (name, f) in runnable(&SPEC) {
            let mut c = c0.to_vec();
            f(a, b, &mut c, m, n, k);
            for i in 0..m * n {
                assert!(
                    SPEC.class.within_bound(want[i], c[i]),
                    "{name} [{i}]: got {:e} oracle {:e}",
                    c[i],
                    want[i]
                );
            }
            assert_eq!(&c[m * n..], &c0[m * n..], "{name} past m*n");
        }
    }

    fn rand_vec(n: usize, seed: u64) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s
                    .wrapping_mul(2_862_933_555_777_941_757)
                    .wrapping_add(3_037_000_493);
                ((s >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn shapes_tails_and_fail_closed() {
        for (m, n, k) in [
            (0usize, 0usize, 0usize),
            (1, 1, 1),
            (1, 7, 3),
            (7, 1, 3),
            (3, 5, 2),
            (8, 8, 8),
            (9, 10, 11),
            (16, 16, 32),
            (64, 64, 64),
        ] {
            let a = rand_vec(m * k, m as u64 + 1);
            let b = rand_vec(k * n, n as u64 + 7);
            let c = rand_vec(m * n, 3);
            check(&a, &b, &c, m, n, k);
        }
        // Fail closed on any short operand.
        let a = rand_vec(4 * 3, 1);
        let b = rand_vec(3 * 5, 2);
        let mut c = rand_vec(4 * 5, 3);
        let before = c.clone();
        for (name, f) in runnable(&SPEC) {
            f(&a[..5], &b, &mut c, 4, 5, 3);
            assert_eq!(c, before, "{name}");
            f(&a, &b[..4], &mut c, 4, 5, 3);
            assert_eq!(c, before, "{name}");
            f(&a, &b, &mut c[..5], 4, 5, 3);
            assert_eq!(c, before, "{name}");
        }
        // Every alignment of A and B.
        let big = rand_vec(2000, 77);
        for off in 0..=64 {
            let (m, n, k) = (5, 9, 7);
            check(
                &big[off..off + m * k],
                &big[off + 3..off + 3 + k * n],
                &rand_vec(m * n, 9),
                m,
                n,
                k,
            );
        }
    }

    #[test]
    fn special_values() {
        let small = f32::from_bits(1);
        let a = [0.0f32, -0.0, small, 1.0, -1.0, f32::NAN];
        let b = [1.0f32, 0.0, -1.0];
        check(&a, &b, &[0.0; 2], 2, 1, 3);
        check(&a, &[small, -small, 0.5], &[f32::NAN, 0.0], 2, 1, 3);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]
        #[test]
        fn random_small(
            m in 0usize..=12,
            n in 0usize..=12,
            k in 0usize..=12,
            a in proptest::collection::vec(-1.0f32..=1.0, 0..=144),
            b in proptest::collection::vec(-1.0f32..=1.0, 0..=144),
            c in proptest::collection::vec(-1.0f32..=1.0, 0..=144),
        ) {
            if a.len() < m * k || b.len() < k * n || c.len() < m * n {
                return Ok(());
            }
            check(&a[..m * k], &b[..k * n], &c[..m * n], m, n, k);
        }
    }
}
