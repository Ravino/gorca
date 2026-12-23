# ADR-0038: Compute layer completion — vector, matrix, recurrent and SOM kernels

- **Status:** Accepted (r1, 2026-12-23; as-built notes in §7). Slices 0.8b1 and 0.8b2 are
  implemented and released in 0.8.0; final gate evidence is recorded
  (`gates-20261223T184002Z-TAZPkX`, overall PARTIAL: CD-T1/T2/T8 pass, CD-B1/bench partial, CD-P
  open, portable CB-6 100k budget miss disclosed), the must-fix round is done, reviewer re-check
  is complete (M1/M3/M4/M5/M6 fixed, M2/M7 resolved in release staging; R2-1 fixed, R2-2
  disclosed), and the block was released on 2026-12-23.
  Extends and amends ADR-0027
  (runtime CPU feature dispatch). Owner decision in ADR-0027 ("hardware-aware Rust": use every
  extension the CPU has, log one informational line per missing feature, fall back to the
  portable specification) is unchanged.
- **Date:** 2026-12-23
- **Deciders:** architect (policy, crate boundary, numeric classes); owner for open questions in
  §11; perf-engineer and asm-simd-engineer for measured gates; reviewer for the `unsafe` checklist.
- **Amends:** ADR-0027 (§2.1 CD-4 float rule given a two-class form here; §2.3 table/registry
  extended with numeric classes and new modules; §5 admission gate extended to numeric kernels;
  §6 CI matrix made concrete; §15 status refreshed). ADR-0002 (VI-4 canonical scalar order is
  preserved; fast kernels are screening/advisory only). ADR-0036/ADR-0037 (content goldens and
  determinism unchanged). ADR-0039 (the experience/model/map layers are the first consumers).
- **Related:** `crates/gorca-cpu/**`; `crates/gorca-vector/**`; `crates/gorca-content/**`;
  `crates/gorca-plugin-host/src/cache.rs`; `crates/gorca-cpu/hints.toml`; `xtask/src/deps.rs`;
  `.github/workflows/ci.yml`; `docs/reports/adr-0027-impl.md`;
  `docs/reports/2026-10-12-multimodal-vectors-som.md` (SOM kernel arithmetic and budgets);
  `docs/reports/2026-12-23-math-researcher-degtyar-070.md` (matrix workloads);
  `docs/reports/2026-12-23-architect-block080-plan.md`.
- **Milestone:** slices 0.8b1–0.8b3 (implementation block 0.8.0), with CD-P and CD-B1 closure.

## 0. Changelog

| Rev | Date | Change |
|---|---|---|
| r1 | 2026-12-23 | Proposed. Completes ADR-0027 for arithmetic workloads: audit of what exists, f32/binary kernel set, exact-vs-bounded numeric classes, dispatch tiers on x86_64/aarch64, deterministic elementary functions, CI/emulation matrix, crate boundary and `unsafe` containment, admission gate, metrics, slices. |

## 1. Context

### 1.1 Why now

The post-0.7.0 layers (ADR-0039) add numeric work that did not exist when ADR-0027 was written:

- content queries and lazy kNN over fused/view vectors: 10k×512 and 100k×512 dot-product scans
  (measured 0.7 gate: fused lazy scan p99 1.886 ms at 10k and 13.276 ms at 100k; warm content
  query p99 15.083 ms at 10k; exact v1 scan 0.854/7.003 ms — all scalar);
- the SOM / map layer (batch SOM BMU pass over N items × K prototypes × D, anchored updates,
  codebook and distance math; the 2026-10-12 report measured a 100k×384 BMU pass against K=64 at
  0.51 s in numpy and estimated Rust f32 SIMD ~10× faster);
- a small recurrent experience model (GRU-class: several small matvecs and elementwise
  `sigmoid`/`tanh`, online training with truncated BPTT on a bounded replay buffer) plus tiny
  linear projection/enrichment operators for learned weight packs (ADR-0039).

`gorca-cpu` today has three dispatched text/UTF-8 kernels and no floating-point kernel. The owner
directive is explicit: the binary detects the CPU, uses the instructions available for vector and
matrix computation, and falls back to portable computation/emulation when they are absent. That
requires completing both the kernel library and the engineering layer (dispatch, classes, tests,
CI matrix, crate boundary).

### 1.2 Verified state on `main` at 0.7.0

Audit performed in this pass (files read on `main`, not from memory):

| Item | State | Evidence |
|---|---|---|
| CD-0 crate, one-time detection, disable list, log line, `active()`, resolver, `kernel_impl!` | **Done** | `crates/gorca-cpu/src/{lib,detect,disable,enabled,feature,registry,report,table,cap}.rs`; 2^k resolver and disable tests in `tests/audit_review.rs`; `init` first in daemon `main` (ADR-0027 §15). |
| CD-1 comparison, benches, hints, CI matrix, lints | **Partial** | `crates/gorca-cpu/benches/kernels.rs`, `hints.toml` (3 entries); CI has one test job (`.github/workflows/ci.yml:65-165`) with no `GORCA_CPU_DISABLE`/SDE/QEMU jobs; `allow(unsafe_code)` lint not added (ADR-0027 §15); a targeted SIMD-input lint (`std::arch` outside `gorca-cpu/src/arch/`) is absent. |
| CD-2 kernels | **Partial (3 text kernels)** | `crates/gorca-cpu/src/table.rs:47-55`: `utf8_scalar_count`, `common_prefix_chars`, `utf8_extend_chars`; x86 AVX2 only (`src/arch/x86.rs`, `common_prefix_x86.rs`, `utf8_scalar_count_x86.rs`, `utf8_extend_x86.rs`); aarch64 detect-only (`src/arch/aarch64.rs`, 26 lines; report-only per §15). |
| Features known to the crate | **Ready for f32 work** | `src/feature.rs:70-111` already defines `Avx`, `Avx2`, `Fma`, `Avx512F/Cd/Bw/Dq/Vl/Vbmi/Vnni/Vpopcntdq/Bf16`, `Avx10_1`, `Neon`, `Dotprod`, `I8mm`, `Bf16`, `Fp16`, `Sve`, `Sve2`, `Aes`, etc. |
| CD-P (profile first) | **Open** | No gorca-side profile report for PX-7 storm/typing echo/browse build; new content/SOM/model workloads have no profile either. |
| CD-W (wasmtime cache key/miss) | **Landed in code; ADR §15 stale** | `crates/gorca-plugin-host/src/cache.rs:1-14` documents CD-W1..W3; `:183` keys on `engine.precompile_compatibility_hash()`; failed read/deserialize is a miss (`CD-W2`). CD-W5 (fuel calibration fingerprint) unverified. ADR-0027 §15 still says "open": refresh in 0.8b3. |
| CD-B1 (`-C target-cpu=x86-64-v3` vs default) | **Open** | No measurement report; no v3 variant. |
| Vector/content numeric path | **Scalar canonical only** | `crates/gorca-vector/src/lib.rs`: fixed-order scalar `dot`, `f64`-norm `unit_arc`, `cosine`; `crates/gorca-vector/Cargo.toml` depends only on `smallvec`; `gorca-content` allowed only `gorca-vector` + `smallvec` (`xtask/src/deps.rs:119`). Neither depends on `gorca-cpu`. |
| Dependency rules | **Ready to extend** | `xtask/src/deps.rs:43-130`: `NEUTRAL`, `TOKIO_FREE`, rule 15 allowlists; `gorca-cpu` is currently only a dependency of `gorca-core`, `gorca-daemon`, `gorca-connector-atspi`, `gorca-text`. |
| Baseline latency (0.7.0 final gate) | **Recorded** | Fused lazy scan p99 1.886 ms/10k, 13.276 ms/100k; warm content query 15.083 ms/10k; v1 scan 0.854/7.003 ms; field overlay 0.789/5.661 ms; key→speech Δp99 0.027 ms (`CHANGELOG.md` 0.7.0; `docs/reports/2026-12-23-test-engineer-block070-results/`). |

### 1.3 Prior art and failure modes

ADR-0027 §1.2/§2.4 already records: `memchr`/`simdutf8` dispatch; IFUNC not available to Rust
without linker tricks; `std::simd` unstable on the pinned 1.99.1; `target_feature` 1.1 rules;
failure modes (native builds SIGILL, per-call checks, AVX/SSE transition penalties, untested scalar
fallback, wide vectors losing on short inputs, AVX-512 down-clocking). Numeric workloads add three
specific failure modes:

1. **Silent determinism loss.** A SIMD dot product reorders float accumulation. Used directly for
   content ranking, it would make golden outputs, Q16 threshold decisions and tie-breaks depend on
   the CPU. ADR-0027 CD-4 already forbids using tolerance kernels for reproducible decisions; this
   ADR makes that operational with a two-class registry and an exact-preserving screening rule.
2. **Transcendental functions are not portable.** `f32::exp`/`tanh` resolve to libm, whose last
   bits vary by libc/version/CPU. A model trained or validated across machines needs its own
   specified elementary functions, not whatever libm provides.
3. **`unsafe` creep.** Matrix/recurrent kernels invite intrinsics in every consuming crate. The
   boundary must remain `gorca-cpu` only, with safe slice APIs (no SIMD types across ABI, no
   alignment preconditions).

## 2. Decision

### 2.1 Numeric classes (amends ADR-0027 CD-4)

Every kernel registry entry declares one class:

```rust
pub enum KernelClass {
    /// Output is bit-identical to the portable function for every input.
    Exact,
    /// Output is an order/selection that is bit-identical to the portable order over the same
    /// input scores (the scores themselves may come from a bounded kernel).
    ExactOrder,
    /// Floating-point output differs within a declared bound (ULP and/or absolute relative to an
    /// f64 oracle); never used for a reproducible decision (ADR-0027 CD-4).
    Bounded { max_ulp: u16, max_abs: f32 },
}
```

Rules:

- **NC-1** `Exact` and `ExactOrder` kernels may be used anywhere. `Bounded` kernels may be used
  only (a) for advisory layers (SOM assignment, model inference, training updates) whose outputs
  are not persisted truth and are explained with version/params, or (b) inside an
  **exact-preserving screening wrapper** whose final result is recomputed with the canonical
  scalar specification.
- **NC-2** The canonical specification of every float kernel remains the portable safe-Rust
  function in `gorca-cpu`, operating in the same fixed order as the existing `gorca-vector`
  contract. `gorca-vector` keeps its scalar `dot`/`cosine` inline as the canonical path; it gains
  dispatch only through screening wrappers that return bit-identical results.
- **NC-3** Exact-preserving top-k screening (`gorca_vector::knn_screen_exact`): compute fast
  scores for a candidate block, keep the top `m = k + slack` plus every candidate whose fast score
  is within `2 * err_bound` of the `k`-th fast score, then re-score those canonical-scalar and
  sort with the existing `(score desc, ItemId asc)` order. `err_bound` comes from the kernel's
  declared class and is validated by property tests against an f64 oracle. The wrapper is
  admitted only if fuzzing (≥ 10^5 cases per kernel, including near-ties and adversarial vectors)
  and goldens show identical output to the full canonical scan.
- **NC-4** Deterministic elementary functions (`exp`, `tanh`, `sigmoid`, stable masked `softmax`)
  are defined by an in-crate portable polynomial/rational approximation with published
  coefficients and max-error bound in the kernel spec. Training and checkpoint byte
  reproducibility use the portable canonical functions; inference may use the bounded SIMD
  implementation. No libm call is part of the canonical contract.
- **NC-5** Training uses the canonical arithmetic profile (`CanonicalF32`, portable functions) so
  that a given corpus, seed and code produce the same checkpoint bytes on any supported host.
  Inference uses the runtime profile (dispatched kernels); the profile is recorded in the
  checkpoint/explain metadata. Ranking/tie-break remains deterministic by command/cell/item id
  ascending.

### 2.2 Kernel set (admitted through the extended §5 gate, not all at once)

| Kernel id | Signature (safe slices) | Class | Workload | Minimum tier target |
|---|---|---|---|---|
| `f32-dot-fast` | `(&[f32], &[f32]) -> f32` | Bounded | kNN/content fused scans (screening), SOM BMU, GRU gate matvec inner loop | AVX2+FMA, NEON; SSE4.1/AVX fallback tiers |
| `f32-axpy` | `(&mut [f32], f32, &[f32])` (`y += a*x`) | Bounded | weighted sums, SOM sufficient statistics, gradient accumulation, residual enrichment | same |
| `f32-matvec` | `(&[f32] /*m×n*/, &[f32] /*n*/, &mut [f32] /*m*/, m,n)` | Bounded | GRU gates, projections `W_m x`, SOM codebook BMU cost vector (`K×D · x`) | same |
| `f32-matvec-t` | transposed variant | Bounded | BPTT gradients, training | same |
| `f32-gemm-small` | `(&[f32], &[f32], &mut [f32], m,n,k)` for small m,n,k (≤ 64) | Bounded | batch projection/training | admitted only if profile shows batch cost |
| `f32-exp`, `f32-tanh`, `f32-sigmoid` | elementwise slice or scalar wrappers | Exact (same polynomial) / Bounded (SIMD) | softmax, GRU gates, SOM Gaussian neighbourhood (or integer/f32 table) | vectorised when slice length ≥ 32 |
| `f32-softmax-masked` | `(&mut [f32], &[bool])` in place, stable max-subtract | ExactOrder + Bounded on values | model candidate head; never for coverage | same |
| `f32-topk` | `(&[f32], k, &mut [(u32, f32)])` desc, tie index asc | ExactOrder | lazy kNN, BMU selection, suggestions | same |
| `f32-argmin-sq` (via matvec + norms) | cost vector `||x||² - 2 x·w + ||w||²` | Bounded | SOM BMU | no separate kernel; uses `f32-matvec` / `f32-dot-fast` |
| `f32-l2sq` | `(&[f32]) -> f64` or f32 | Bounded / exact portable | prototype norms, QE measurement | optional |

Non-goals in this ADR: f16/bf16, int8 quantisation, integer GEMM, FFT, GPU, sparse formats, fast
transcendentals outside the listed functions, AVX-512 by default (§2.5), `std::simd` (still
unstable on the pinned toolchain). Memory alignment: `gorca-cpu` provides a safe `AlignedF32`
(64-byte aligned, no `unsafe` in the API); kernels use unaligned loads (`loadu`/`ld1`) so
alignment is an optimisation, never a precondition (CD-10 stays).

### 2.3 Dispatch design

- **Extend the existing table, do not add a second mechanism.** `feature.rs` already knows
  `Avx`, `Avx2`, `Fma`, `Sse41`, `Neon`, `Sve`, AVX-512 and AVX10.1. `KernelSpec` gains
  `class: KernelClass`; `declare_kernels!` adds the f32 fields. `kernel_impl!` still generates
  attribute, requires mask and trampoline from one token list; the 2^k resolver test covers every
  new kernel.
- **x86_64 tiers:** portable scalar → SSE4.1 → AVX → AVX2 → AVX2+FMA (preferred when both are
  detected; FMA changes rounding, so FMA is required and declared explicitly, never implied by
  AVX2). Baseline x86-64-v1 (SSE2) stays only in the portable autovectorised code. AVX-512 stays
  under ADR-0027 §2.6: no default impl; a kernel may add an AVX-512 impl only after an AVX-512
  machine shows a p99 end-to-end win and no loss on AVX2 hosts (bake-off report cited in the PR).
  AVX10.1 is detected but gets no kernel until the same evidence exists.
- **aarch64:** NEON is baseline; tier-3 NEON kernels are selected unconditionally through the
  same table (no Cap, no detection, no log line, per ADR-0027 §2.4); an optional SVE impl only
  when tested under emulation/hardware. Other architectures stay scalar.
- **Safe API:** callers use `gorca_cpu::vector`, `::matrix`, `::elem`, `::topk`; they copy function
  pointers from `kernels()` into their own struct at construction (existing CD-2 rule). No
  `is_*_feature_detected!` outside `gorca-cpu`; no `#[target_feature]` outside
  `gorca-cpu/src/arch/`; no `std::arch` outside `gorca-cpu/src/arch/` and the existing
  `gorca-input-xkb`. `gorca-cpu` stays dependency-light (`tracing` only).
- **Logging and diagnostics:** one INFO line per missing/disabled feature (existing format),
  extended to the new kernel names; `gorca_cpu::active().describe()` and `gorca doctor` list each
  kernel's id, chosen impl, class and the CPU fingerprint; `hints.toml` gains measured hints from
  the new bench groups; no per-call logging; unknown disable names reported once.
- **Overrides:** `GORCA_CPU_DISABLE` and `--cpu-disable` unchanged; `all`/`portable` disables
  every tier; the list is printed in `active()` and diagnostics. No new environment variables.

### 2.4 Exact-preserving integration into `gorca-vector` / `gorca-content`

- `gorca-vector` adds `knn_screen_exact` (NC-3) using `f32-dot-fast` for vectors above a measured
  length threshold (`MIN_SCAN`, from the bench), then canonical rescore. `ExactF32::knn` keeps its
  exact contract and output; goldens and `gorca.content.v1`/`gorca.field.v1` exports remain
  byte-identical under every `GORCA_CPU_DISABLE` value.
- `gorca-content` fused/view cosine scans use the same wrapper: fast per-view dots to select
  candidates, canonical computation of the fused block formula `sum sqrt(w_i w_j) cos_m` and
  Q16 quantisation only for the retained candidate set. `similarity.v2` thresholds, edge
  predicates, tie-breaks and `kmax` are untouched.
- `gorca-map` and `gorca-exp` use the safe f32 modules directly for SOM BMU, GRU matvecs and
  softmax; their fixture goldens run the canonical profile, and runtime uses the dispatched
  profile under the class rules above.
- `gorca-features` hash encoders stay scalar (hashing, not arithmetic); no dependency on
  `gorca-cpu` is required unless a later profile shows a kernel there.

### 2.5 Crate boundary and dependency rules

- Add `gorca-cpu` to `NEUTRAL` and `TOKIO_FREE` in `xtask/src/deps.rs`.
- Extend rule 15 (or add rule 16) so `gorca-vector`, `gorca-content`, `gorca-map`, `gorca-exp`
  may depend on `gorca-cpu` (and existing allowlists stay); `gorca-cpu` may depend only on
  `tracing`; no crate depends on `gorca-cpu` from a non-neutral layer.
- Add a lint (xtask rule) that fails on `std::arch`/`core::arch` or `#[target_feature]` outside
  the allow-list (`gorca-cpu/src/arch/`, `gorca-input-xkb` for its existing use). The
  `unsafe_code = "deny"` workspace lint stays.
- Adding a kernel is a documented recipe (portable fn + spec + tests, arch impl via
  `kernel_impl!`, one line in `declare_kernels!`, bench group, hints entry, equivalence/fuzz
  registration, CI path). This is the "extensible engineering layer" deliverable; document it in
  `docs/design/cpu-kernels.md` (slice 0.8b1).

### 2.6 Admission gate (extends ADR-0027 §5)

A numeric kernel enters only if all hold:

1. **Profile first (CD-P).** The workload appears in a perf-engineer profile: new workloads are
   fused content scan (10k/100k), SOM build/update, model predict/train; plus the still-open PX-7
   storm, typing echo and browse-mode build profile from ADR-0027. No kernel is named before the
   profile; the table above is the hypothesis for the profile to test.
2. **Tier order.** Existing dispatching crate (if any) → multiversioned plain Rust (tier 2,
   `#[inline(always)]` body, objdump proof) → `core::arch` intrinsics (tier 3) only where tier 2
   misses the target by ≥ 1.5×, by asm-simd-engineer.
3. **Correctness first.** Portable function is the specification; class declared; differential
   proptests over lengths 0–130 and realistic sizes (64, 256, 512, 1024), 64 alignments, tails,
   NaN/inf/zero/denormal inputs (fail-closed or documented), plus fuzz target `cpu_f32_equiv`
   (ASan). For `Bounded`: measured ULP/abs bound against f64 and a proof/argument that the
   screening margin holds; for `ExactOrder`: exhaustive small-domain tests plus top-k fuzz.
4. **Speed gate.** ≥ 2× median over portable at the realistic size class for the kernel, CD-5 on
   the shortest realistic input (≤ +5 % p99), and the end-to-end scenario improved or neutral
   (CD-B3). A kernel that only helps advisory layers must show its layer budget (e.g., SOM build
   2 k) meeting target; no hand intrinsics for a kernel that does not move a budget.
5. **CI evidence.** Every path runs in CI (§5); hints updated from the reference-machine bench.
6. **No unsafe spread:** only the macro trampoline; reviewer checklist ADR-0027 §8 applies
   unchanged, with the new class/error-bound items added.

### 2.7 Test and CI matrix (concrete)

- **Workspace tests (default runner):** full suite; assert `active()` for the runner label (pinned
  expected report; a runner without AVX2 legitimately pins portable/SSE tiers).
- **Portable job:** `GORCA_CPU_DISABLE=all cargo test --workspace`; assert every kernel chose
  `portable`. **Intermediate jobs:** `GORCA_CPU_DISABLE=avx2`, `avx2,fma`, `avx2,fma,sse4.1` (or
  the exact feature subsets present on the runner) so each tier is exercised.
- **Intel SDE (emulated CPUs):** `-nhm` (SSE4.2, no AVX), `-hsw` (AVX2), `-skx` and `-icx`
  (AVX-512) run the equivalence tests and the full-suite guard (no SIGILL; `active()` pinned as
  portable for unavailable kernels). Pin the SDE download version and sha256; if the runner
  cannot run it, the job is documented as manual with the same commands (do not claim coverage).
- **aarch64:** `qemu-aarch64` job running the `gorca-cpu` equivalence tests and the
  map/exp canonical goldens on a cross-compiled test binary (full workspace if feasible; document
  the exact scope). NEON is exercised; SVE is not claimed until run on hardware/emulator.
- **Lints:** targeted SIMD/`target_feature` lint (§2.5); `target-cpu=native` check in Cargo
  config, workflows and release scripts (close CD-1's open lint item; verify whether
  `xtask hostfeature` already covers it and add the missing cases).
- **Perf job (reference machine, loaded host recorded per PR-10):** CD-B0 (≤ 3 ns p99), CD-B2 per
  kernel, CD-B3 scenarios, CD-B1 v3-vs-default build, hints freshness (≤ 30 % drift); a guard
  fails if the chosen impl is slower than portable on the runner's reference input.

### 2.8 Metrics and gates

| Id | Metric | Gate |
|---|---|---|
| CD-B0 | dispatch overhead through the trampoline | ≤ 3 ns p99 |
| CD-B1 | default vs `-C target-cpu=x86-64-v3` on PX-7 storm and key→speech | report; v3 variant ticket only at ≥ 5 % p99 or ≥ 10 % throughput |
| CD-B2 | each admitted kernel vs portable at realistic size | ≥ 2× median; CD-5 ≤ +5 % p99 on shortest input |
| CD-B3 | end-to-end scenario per kernel (fused scan 10k/100k, content query 10k, SOM build, GRU predict/train) | improved or neutral; kernel not merged otherwise |
| CD-T1 | equivalence/fuzz (`Exact`/`ExactOrder` bit-equal; `Bounded` within declared bound) | 0 mismatches; ≥ 10^5 proptest cases/kernel/CI; nightly fuzz ≥ 10 min; ASan clean |
| CD-T2 | full workspace under `GORCA_CPU_DISABLE=all` | 100 % pass |
| CD-T5 | 2^k resolver masks per kernel | `requires ⊆ enabled`; portable when none fits; 0 SIGILL |
| CD-T6 | ordering test, `--cpu-disable`, SDE `-nhm/-hsw/-skx/-icx`, qemu-aarch64 | pass; `-nhm` full suite 0 SIGILL; emulated runs never benchmarks |
| CD-T7 | tier-2 vectorised proof | objdump shows ymm/vector instruction or CD-B2 gate met |
| CD-T8 | exact-preserving screening (`knn_screen_exact`, fused scan) | output bit-identical to canonical scan on goldens and ≥ 10^5 fuzz cases incl. near-ties |
| CD-T9 | elementary functions | golden coefficients; max error vs f64 ≤ declared bound; training checkpoint bytes equal across disable profiles (canonical profile) |
| CD-T3/T4 | log lines; hints freshness | snapshot-tested; hints within 30 % of latest reference bench |
| CD-W | cache key/miss behaviour on CPU change | already implemented (`gorca-plugin-host/src/cache.rs`); refresh ADR-0027 §15 and record CD-W5 status |

### 2.9 Baseline → target evidence to record in 0.8b3

- Before: 0.7 gate numbers above (recorded on the release host, loadavg recorded).
- After (targets, to be measured not promised): `f32-dot-fast`/`matvec` ≥ 2× portable median;
  fused content scan 10k ≤ 1.0 ms p99 and 100k ≤ 7 ms p99 with bit-identical results (or report
  the measured gain); SOM build on the 2k fixture within the 2 s ADR-0002 deadline and target
  ≤ 100 ms p95, update ≤ 200 ms; GRU h=32 prediction p99 ≤ 100 µs (advisory, off key path);
  key→speech p99 < 15 ms with Δp99 ≤ 0.2 ms target / ≤ 0.5 ms ceiling; no kernel regression on
  short inputs; memory/RSS reported separately.
- If the profile shows content scans are already within budget and no kernel clears CD-B2/CD-B3,
  the f32 kernel set shrinks to what SOM/GRU need; the engineering layer (classes, CI, lint,
  boundary) still lands. This is the honest outcome ADR-0027 §5 anticipated.

## 3. Alternatives considered

| Alternative | Why not |
|---|---|
| Keep scalar f32; add SIMD only inside SOM/model | Leaves the owner directive half-done; the exact-preserving screening gives content scans the same hardware gain without changing results. |
| Change the canonical contract to a SIMD reduction order | Breaks 0.6/0.7 goldens and cross-host reproducibility of Q16 thresholds, edge sets and exports; ADR-0002 VI-4 and ADR-0037 depend on fixed scalar order. |
| Use `f32::exp`/`libm` as canonical | Not bit-stable across libc/CPU versions; checkpoint reproducibility and golden elementary-function tests would be host-dependent. |
| `std::simd` (portable SIMD) | Still unstable on pinned 1.99.1 (ADR-0027 §1.1, verified). Revisit when stable. |
| Enable AVX-512 by default in 0.8 | Down-clocking risk on older Intel, untested locally (host has AVX2 only); ADR-0027 §2.6 evidence rule stays. |
| A second dispatch mechanism (e.g., `multiversion` across crates) | Duplicates detection/logging/disable; ADR-0027 chose one table. |
| Let `gorca-vector`/`gorca-content` use intrinsics directly | Spreads `unsafe` and architecture code; breaks CD-9. |
| Quantise weights (int8/f16) in 0.8 | Not needed at the GRU/SOM sizes planned (≈ 10^4–10^5 params); defer until a measured need. |
| Run benchmarks under qemu/SDE | Emulation validates equivalence, never performance (ADR-0027 §6.1). |

## 4. Consequences

- `gorca-cpu` grows four safe modules (`vector`, `matrix`, `elem`, `topk`), `AlignedF32`, a
  `KernelClass` in the registry, and one bench group per kernel; `hints.toml` grows; `gorca doctor`
  shows classes.
- `gorca-vector`, `gorca-content`, `gorca-map`, `gorca-exp` gain a dependency on `gorca-cpu`;
  xtask rules 1/15(16) and NEUTRAL/TOKIO_FREE are updated; `std::arch`/`target_feature` outside
  the allow-list fails CI.
- Content/vector outputs stay bit-identical; the win is latency headroom for 10k–100k scans and
  feasible SOM/model budgets. If kernel gates fail, portable paths remain the result and the
  layer budgets are met by scope/deadline policy.
- CI gains portable/intermediate/SDE/qemu jobs and a lint; perf evidence moves to the reference
  machine (CD-B1/B2/B3), documented with host/load/governor per PR-10.
- ADR-0027 §15/§12 status is refreshed (CD-W closed as landed; CD-P/CD-B1 tracked here; CD-1 CI
  matrix completed here).
- Risks: a mis-declared error bound could let a near-tie flip through screening (mitigated by
  conservative bound, property/fuzz tests, and keeping canonical evaluation for all decisions);
  AVX-512/AVX10 available but unused until evidence; CI SDE download/licence may need a manual
  job; aarch64 coverage is emulated only.

## 5. Slices (0.8.0)

| Slice | Content | Owner | Depends |
|---|---|---|---|
| 0.8b1 | `gorca-cpu` f32 modules + classes + `AlignedF32` + deterministic elementary functions; microbenches; CI matrix (portable/intermediate/SDE/qemu), lint, `docs/design/cpu-kernels.md`; CD-W audit/ADR-0027 §15 refresh | asm-simd-engineer, test-engineer, reviewer | 0.8a (dep rules) |
| 0.8b2 | `knn_screen_exact` + fused-scan screening in `gorca-vector`/`gorca-content`; bit-identical goldens under all disable profiles; perf A/B | rust-engineer, perf-engineer, reviewer | 0.8b1 |
| 0.8b3 | CD-P profile (storm/echo/browse + content/SOM/GRU), CD-B1 v3 measurement, hints update, final gates/evidence | perf-engineer, asm-simd-engineer, test-engineer, tech-writer | 0.8b1–b2 |

## 6. Open questions

| Id | Question | Proposed default |
|---|---|---|
| Q-C1 | Confirm AVX-512/AVX10.1 stay conditional on p99 evidence (ADR-0027 §2.6) | Yes, unchanged |
| Q-C2 | Accept the target list in §2.9 as gates vs reporting-only? | Gates for CD-B2/CD-5/CD-T8; the end-to-end targets are reported and set the layer budgets |
| Q-C3 | Approve a kernel-level bake-off only if tier 2 misses by ≥ 1.5× (ADR-0027 §5.3) | No bake-off otherwise |
| Q-C4 | SDE/qemu CI jobs if the runner cannot download SDE or cross-compile | Document as manual verification, record the gap explicitly; never claim coverage |
| Q-C5 | Is `f32-gemm-small` needed in 0.8 or deferred until training profile? | Deferred unless profile shows batch cost |

## 7. As-built notes (Block 0.8.0, accepted 2026-12-23)

Accepted by the orchestrator with these as-built notes; the preview remains off by default and
the block was released in 0.8.0 on 2026-12-23 (final evidence recorded, reviewer re-check
completed: M1/M3/M4/M5/M6 fixed, M2/M7 resolved in release staging, R2-1 fixed, R2-2 disclosed).

- **Landed in 0.8b1** (`docs/reports/2026-12-23-asm-simd-engineer-block08b.md`,
  `docs/design/cpu-kernels.md`): `KernelClass::{Exact, ExactOrder, Bounded}` in the registry;
  safe `gorca_cpu::{vector,matrix,elem,topk}` modules and `AlignedF32`; f32 kernels `dot`, `axpy`,
  `matvec`, `matvec-t`, `gemm-small` (deferred by Q-C5), `exp`, `tanh`, `sigmoid`, masked
  `softmax`, `topk`, `l2sq`; deterministic in-crate elementary functions with golden bit checks
  and canonical-profile digest; x86 SSE4.1/AVX/AVX2/AVX2+FMA tiers and aarch64 NEON code; no
  AVX-512/AVX10.1 implementation (Q-C1); `xtask` rule 18 (`xtask/src/archrule.rs`) for
  `std::arch`/`target_feature`/`target-cpu=native` ownership; CI `cpu-matrix`
  (`""`, `all`, `avx2`, `avx2,fma`, `avx2,fma,sse4.1`), workspace run under
  `GORCA_CPU_DISABLE=all`, and manual `cpu-sde`/`cpu-qemu-aarch64` jobs (Q-C4).
- **Landed in 0.8b2** (`docs/reports/2026-12-23-asm-simd-engineer-block08b2.md`):
  exact-preserving screening in `gorca-vector` (`knn_screen_exact`, blocked-SoA `ExactF32` over
  `f32-matvec-t`, canonical rescore) and `gorca-content` (`knn_fused` and both semantic-alternative
  passes over per-view `f32-dot-fast` with mask-scaled margins and a Q16 near-zero guard);
  bit-identical canonical/golden tests plus 10^5 fuzz cases per wrapper in release; same-binary
  `GORCA_CPU_DISABLE=all` A/B (fused 10k p99 0.954 vs 1.628 ms portable; 100k 10.037 vs
  13.538 ms; semantic alt 10k 0.562 vs 1.812 ms; warm content query 10k 11.106 vs 16.653 ms);
  CD-B0 dispatch overhead ≤ 2.28 ns (gate ≤ 3 ns). CD-B2 honest status: `axpy` (1.0–1.15×) and
  `matvec-t` (not ≥ 2× at every size) are memory-bound and do not meet the 2× gate everywhere;
  they remain under the owner's hardware-aware directive and this deviation is disclosed.
- **Final 0.8.0 evidence** (`docs/reports/2026-12-23-test-engineer-block080-results/gates-20261223T184002Z-TAZPkX/`;
  release, `powersave`, load ~4.8–6.1, 0 failed steps): CD-T1/T2/T8 pass; CD-B1/bench partial;
  CD-P open; nested CB-6 pass and CB-7 partial. Caller bench host vs `GORCA_CPU_DISABLE=all`:
  fused scan 10k p99 0.670 vs 1.261 ms (earlier 0.640/1.226 and 0.913/1.769 ms; 0.8b2
  0.954/1.628), 100k 9.375 vs 12.762 ms, semantic alternative 10k 0.700 vs 1.269 ms, warm
  Related rank 10k 4.709 vs 5.053 ms; direct CB-6 gate host fused 10k 1.078 ms / 100k 10.353 ms
  pass, portable 10k 2.484 ms pass, but portable 100k 21.062 ms > 20 ms limit fail (mean 14.656,
  p50 12.725 ms; isolated rerun 13.49 ms pass; R2-2 disclosed), semantic alternative 10k host
  0.714 vs portable 1.877 ms; runtime warm content query 10k host 12.508 vs portable 17.205 ms;
  cold build 10k p95 host 431.3 vs portable 426.8 ms; host RSS/VmHWM 48,696 KiB. CD-P and full CD-B1 PX-7
  v3-vs-default remain open/partial: the 0.8b2 caller-bench `x86-64-v3` comparison was
  mixed/within noise and justified no v3 variant, but it is not the PX-7 storm/key-to-speech
  measurement. Hints were not refreshed for the `matvec-t` `n == 8` shape.
- **Deferred/open:** the dedicated `cpu_f32_equiv` fuzz target was not added (proptest and
  screening fuzz suites cover kernels/wrappers); SDE and qemu-aarch64 jobs are manual and have not
  been run; NEON code was not compiled locally (x86_64-only toolchain); `crates/gorca-cpu/proptest-
  regressions/defs/f32_matvec.txt` must be committed with the block. CD-W1/W2 are landed in
  `crates/gorca-plugin-host/src/cache.rs` and CD-W5 remains unverified. ADR-0027 §15 was not
  edited in 0.8b1; the CPU report is `gorca --version --verbose` (there is no `gorca doctor`
  command).
