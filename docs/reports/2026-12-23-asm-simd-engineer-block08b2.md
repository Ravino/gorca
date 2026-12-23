# Block 0.8b2 — caller screening and wiring (ADR-0038)

Date: 2026-12-23. Author: asm-simd-engineer. Scope: slices 0.8b2 of
`docs/reports/2026-12-23-architect-block080-plan.md` and ADR-0038 (NC-1/NC-3, CD-B3,
CD-T8), plus the 0.8b1 residuals recorded below. No commits, no ADR edits.

## 1. What was wired

Screening is **exact-preserving**: bounded `gorca-cpu` kernels only *propose* candidates
(`k + slack` top scores plus every candidate within the declared `2 * err_bound` band, and
for Q16 outputs one extra Q16 bucket with a near-zero clamp guard). Every proposed candidate
is rescored with the canonical scalar specification and sorted with the canonical tie-break.
The screening fast path is taken only when the resolved kernel for the corresponding primitive
is accelerated; under `GORCA_CPU_DISABLE=all` (or a non-SIMD host) the original canonical
scan runs unchanged, which also makes the disable-all run the A/B reference path.

Files changed/added in this slice:

- `crates/gorca-vector/src/lib.rs`, `Cargo.toml`, `benches/knn_scan.rs`, `src/tests.rs`
  - Public `knn_screen_exact(q, candidates, k, filter)` over plain unit-normalised candidate
    slices; fast scores from `gorca_cpu::vector::dot` (`f32-dot-fast`), band
    `2 * gorca_cpu::vector::dot_error_bound(max_dim)`.
  - `ExactF32` blocked-SoA screening (`MIN_SCAN = 128`): each `dim x 8` block is an
    `f32-matvec-t` shape (`A^T q`); canonical per-lane rescore via `exact_dot_lane` reproduces
    `scan_block` bit-for-bit. `knn`/`knn_screen_exact`/`knn_cancelled` keep the old paths for
    `dim < MIN_SCAN`, `dim > 4096`, non-finite/out-of-domain scores, and large `k`.
  - Near-band selection uses the exact-order `gorca_cpu::topk` wrapper.
- `crates/gorca-content/src/fusion.rs`, `similarity.rs`, `semantic.rs`, `Cargo.toml`,
  `benches/scan.rs`, `src/tests.rs`
  - `PreparedFusedQuery::score_fast_f64`: bounded per-view `cpu_dot` on the stored candidate
    vectors, weighted by the precomputed mask scales; fast threshold rejection mapped to
    cosine space (`threshold_min_cos(eff)`, `NEG_INFINITY` for `eff == 0`).
  - `PreparedMaterializedQuery::score_fast_f64`: candidate weighted view norms from stored
    norms plus bounded per-view fast dots; avoids the 512-dimensional f64 fusion and
    normalisation on rejected candidates.
  - Margins derived from the declared `f32-dot-fast` class: `fused_screen_margin()`
    (~1.62e-4) and `materialized_screen_margin()` (~4.16e-4); selection band is
    `2 * margin + Q16_STEP` with a `kth <= band` guard that rescores all retained candidates
    near the Q16 zero clamp.
  - `knn_fused` and both `semantic_alternative` passes screen; `score_q16`/`fused_cos_q16`/
    `materialized_fused_cos_q16` and `rank_related_v2` full rank lists stay canonical.
- `crates/gorca-cpu` (needed by the caller shape, plus 0.8b1 bounds)
  - `KernelClass::abs_error_bound`, `vector::dot_error_bound`,
    `matrix::matvec_t_error_bound` (declared class + accumulation slack).
  - `matvec_t` x86 AVX/AVX2/SSE4.1: special case `n == 8` (the SoA block shape) now keeps
    four independent row accumulators in registers across all rows. A single accumulator
    was FMA-latency-bound (one dependent chain per block, 303 µs/10k); four streams hide the
    latency (203 µs/10k). Reassociated row sum stays far inside the declared `64 ulp / 1e-3`
    class and every screening candidate is rescored canonically.
  - `crates/gorca-features` stays scalar by ADR-0038 section 2.4 (hashing, not arithmetic);
    only an `encode` benchmark was added.
  - `crates/gorca-cpu/proptest-regressions/defs/f32_matvec.txt` is present on disk and must
    be committed with this work (`git status --short` shows the directory as untracked; no
    commit was made in this slice).

## 2. Equivalence evidence (CD-T8 / CD-T1 / CD-T2)

All numbers are bit-level comparisons; "goldens" are the checked-in Python-derived fixtures.

- Existing content goldens and export/quality gates pass unchanged on host SIMD and with
  `GORCA_CPU_DISABLE=all`: `cargo test -p gorca-content` (33 passed, 1 ignored stress test),
  `cargo test -p gorca-represent` (27+6 passed), `content_gates` (CB-5 quality metrics and
  CB-7 store results identical to the recorded gates).
- `crates/gorca-vector/src/tests.rs`:
  - `screened_scan_and_free_wrapper_match_canonical_with_near_ties`: D=128/256/512, k=1/10/30,
    filters, duplicated/near-tied candidates; `ExactF32::knn`, `ExactF32::knn_screen_exact`
    and free `knn_screen_exact` match a direct canonical oracle bit-for-bit.
  - Existing `batched_topk_matches_full_sort_scores_bits_ties_and_filters` now exercises the
    screening path at D=256 for k=16/17 and the canonical fallbacks for other k.
- `crates/gorca-content/src/tests.rs`:
  - `screening_fast_scores_stay_within_declared_margins`: fused fast vs canonical f64 score
    and materialized fast vs canonical pre-Q16 cosine over 12 masks and short/long queries,
    all within the declared margins; Q16 bucket relation checked.
  - `knn_fused_screening_matches_canonical_scan_bit_for_bit`: 240 candidates with masks,
    duplicates, null slots, near-ties, unrelated zero-clamp vectors, thresholds
    0/30000/58982/65535, k=1..240, filters; output slices identical.
  - `semantic_alternative_screening_matches_canonical_reference`: 180 views, masks, nulls,
    duplicates, near-ties, enrichment on/off, tau 0/30000/58982; result identical to the
    canonical algorithm.
  - Existing dense prepared-scan and Python golden tests pass unchanged.
- **CD-T8 10^5 fuzz** (release, `#[ignore]` stress tests; also run under disable-all):
  - `screening_fuzz_100k_cases_match_canonical`: 100,000 free `knn_screen_exact` cases
    (D=32, near-ties/duplicates, varying filters/k/queries) + 100,000 `ExactF32` cases
    (D=128, near-ties/duplicates, varying filters/k/queries): 0 mismatches.
  - `fused_scan_screening_fuzz_100k_cases_match_canonical`: 100,000 fused-scan cases
    (4 query pools, near-ties/duplicates/null/mask mixes, varying tau/k/filter): 0 mismatches.
  - Logs: `/tmp/block08b2_vector_fuzz.log`, `/tmp/block08b2_content_fuzz.log`.
- Test commands: default host and `GORCA_CPU_DISABLE=all` for `gorca-cpu` (71 + 4 + 4 + 1),
  `gorca-vector` (7), `gorca-content` (33), `gorca-features` (21), `gorca-represent` (27+6)
  all passed.

## 3. Caller benchmarks (before/after)

Conditions (recorded with each run): Debian 13, Intel Core Ultra 9 285H (AVX2+FMA detected),
`taskset` not pinned for these runs (criterion uses process CPU), governor `powersave`,
release profile, shared host with other agents active. Host load averages: ~2.9-3.9 during
default criterion runs, ~2.9-3.2 during first CB-6/R9 runs, 4.4-5.9 during the v3 run.
"Portable" = same binary run with `GORCA_CPU_DISABLE=all` (canonical path, screening skipped).
Recorded 0.7.0 baselines from ADR-0038/CHANGELOG are shown for orientation; they were measured
on the reference host with a different harness/load, so same-binary portable is the primary
A/B.

| Benchmark | Host SIMD | Portable (`GORCA_CPU_DISABLE=all`) | 0.7.0 reference |
|---|---|---|---|
| CB-6 fused lazy scan 10k p99 (`content_perf`) | **0.954 ms** (first run 1.325) | 1.628 ms | 1.886 ms |
| CB-6 fused lazy scan 100k p99 | **10.037 ms** (first run 11.311) | 13.538 ms | 13.276 ms |
| CB-6 semantic-alt 10k p99 | **0.562 ms** (first run 0.800) | 1.812 ms | — |
| CB-6 runtime warm content query 10k p99 | **11.106 ms** | 16.653 ms | 15.083 ms |
| CB-6 runtime warm content query 2k p99 | **2.380 ms** | 3.223 ms | — |
| CB-6 runtime cold build 10k p95 | 405.5 ms | 410.6 ms | — |
| CB-6 runtime cold build 2k p95 | 85.2 ms | 82.7 ms | — |
| R9 scan 10k p99 (`representation_gates`) | **0.817-0.838 ms** | 0.929 ms | 0.854 ms |
| R9 scan 100k p99 | **6.092-6.306 ms** | 6.227 ms | 7.003 ms |
| R9 warm query p99 | 0.317-0.367 ms | 0.325 ms | — |
| R9 encode text p99 | 6.67-7.19 µs | 6.646 µs | — |
| Criterion v1 scan 10k median (`knn_scan`) | **203 µs** | 230 µs | — |
| Criterion v1 scan 100k median | 5.77 ms | 5.44-5.79 ms | — |
| Criterion fused scan 10k median (`scan`) | **400 µs** | 1.151 ms | — |
| Criterion fused scan 100k median | **9.91 ms** | 14.088 ms | — |
| Criterion semantic-alt 10k median | **546 µs** | 1.201 ms | — |
| Criterion warm rank related-v2 10k median | 4.27 ms | 4.74 ms (noise) | — |
| Criterion encode text/struct (scalar) | 9.95 µs / 7.63 µs | unchanged (no kernel) | — |
| Harness CB-6 gate (`--quick`, loadavg 2.55) fused 10k / 100k p99 | **0.807 / 10.126 ms** | — | 1.886 / 13.276 ms |
| Harness CB-6 gate semantic-alt 10k p99 | **0.490 ms** | — | — |
| Harness CB-6 gate runtime warm query 10k p99 | **10.338 ms** | — | 15.083 ms |
| Harness CB-6 gate runtime cold build 10k p95 | 402.5 ms | — | — |

Notes: v1 scan is ~12% better at 10k (in-cache) and neutral at 100k (102 MB scan is memory
bandwidth bound; both paths read the same data). Warm content query through the real runtime
improves despite full-list `rank_related_v2` staying canonical, because its kNN/enrichment
stage uses `knn_fused`; the synthetic sparse warm-rank benchmark is neutral. `gorca-features`
is scalar by ADR-0038 section 2.4 and has no before/after delta; the benchmark records its
scalar cost. Encoding gate numbers are unchanged within noise.

Harness run: `python3 tests/harness/content/gate_runner.py --run-dir
target/content-gates-080b2-20261223-165753 --profile release --quick` (conditions loadavg
2.552, governor powersave). All content-related gates pass/partial-as-expected in quick mode:
CB-1..CB-5, CB-7, CB-9, CB-10; CB-6 measured (quick mode skips the old v1/field-overlay perf
only); CB-8 reports fail because the concurrent 0.8c config work moved schema 11 and
`gorca config check` now exits 1 on warning fixtures; the build, all test suites, CB-8 private
N2, exports and xtask steps exited 0. The harness run directory keeps every log and
`gates-result.json` (not overwritten).

Logs (host/portable): `/tmp/block08b2_content_perf_scan_host2.log`,
`/tmp/block08b2_content_perf_scan_portable.log`,
`/tmp/block08b2_content_perf_runtime_host.log`,
`/tmp/block08b2_content_perf_runtime_portable.log`,
`/tmp/block08b2_representation_r9_host2.log`,
`/tmp/block08b2_representation_r9_portable.log`,
`/tmp/block08b2_knn_scan_host3.log`, `/tmp/block08b2_content_bench_host.log`,
`/tmp/block08b2_content_bench_portable.log`, `/tmp/block08b2_encode_host.log`.

## 4. CD-B1 (x86-64-v3 build) and other residuals

- **CD-B1 partial measurement (not full PX-7 storm/key→speech):** built the caller benches
  with `RUSTFLAGS='-C target-cpu=x86-64-v3' CARGO_TARGET_DIR=target/v3` and ran the same
  shapes. v3 host vs default host: v1 scan 10k 210 µs vs 203 µs, 100k 5.83 ms vs 5.77 ms;
  fused 10k 447 µs vs 400 µs, 100k 9.34 ms vs 9.91 ms; semantic 10k 429 µs vs 546 µs; warm
  rank 4.67 ms vs 4.27 ms. v3 with `GORCA_CPU_DISABLE=all`: v1 240 µs / 5.79 ms; fused
  1.073 / 12.594 ms; semantic 1.065 ms; warm 4.94 ms. The v3 run was under higher load
  (4.4-5.9), differences on the same-binary accelerated paths are mostly within noise and
  mixed; **no v3 variant ticket is justified by these numbers**. Full CD-B1 on PX-7 storm and
  key→speech remains open for 0.8b3 / perf-engineer (reference machine).
- **CD-P:** still open; no full PX-7 storm/typing echo/browse-mode profile was taken here.
  These caller benchmarks are not a substitute for the CD-P profile. Hints freshness was not
  re-measured for the new `matvec_t` `n == 8` shape; the 0.8b3 reference perf job owns that
  and the full PX-7 measurement.
- **NEON compile check:** not possible locally (project toolchain has x86_64 targets only; no
  aarch64 target installed). The manual `cpu-qemu-aarch64` CI job covers it; NEON is not
  claimed measured. `matvec_t` n=8 register specialization is x86-only; aarch64 keeps the
  general NEON implementation.
- **CI profile entries validated:** `.github/workflows/ci.yml` parses with the expected
  `cpu-matrix` profiles (`""`, `all`, `avx2`, `avx2,fma`, `avx2,fma,sse4.1`), and
  `cargo test -p gorca-cpu --test f32_api` passes locally for each intermediate profile as
  well as host/all; manual SDE/qemu jobs remain explicitly optional/unverified.
- **`xtask` gates:** `cargo xtask deps`, `cargo xtask strings` (1300 literals, 280 allowed)
  and `cargo xtask legacy` all pass; the earlier concurrent `gorca-core` strings failure was
  fixed by the other slice before this run. `cargo clippy --workspace --all-targets -- -D
  warnings` and `cargo fmt --all -- --check` pass.
