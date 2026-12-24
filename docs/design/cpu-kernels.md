# CPU kernels and runtime dispatch

Status: kernels implemented in slice 0.8b1 (2026-12-23); caller screening/wiring in slice
0.8b2 (2026-12-23) per [ADR-0038](../adr/0038-compute-layer-completion.md) and
[ADR-0027](../adr/0027-runtime-cpu-feature-dispatch.md). Crate: `crates/gorca-cpu`.
This document is the kernel recipe required by ADR-0038 section 2.5.

## 1. Layers

- **Detection and dispatch** (ADR-0027): `init()` runs once as the first statement of the
  daemon's `main`; `GORCA_CPU_DISABLE` / `--cpu-disable` switches features off transitively
  (`Feature::requires`); `kernels()` is the `'static` function-pointer table; `active()`
  resolves lazily for tests; `log_report()` emits one INFO line per missing/disabled feature.
  Detection macros live only in `src/arch/` (`x86.rs`, `aarch64.rs`).
- **Registry**: `KernelSpec { id, portable, impls, min_len, class }`. The resolver picks the
  first implementation whose `requires` mask is a subset of the enabled (detected minus
  disabled) feature set; otherwise `portable`. Every kernel has a safe portable function that
  is the specification.
- **Safe modules** callers use: `gorca_cpu::vector` (`dot`, `axpy`, `l2sq`, advisory
  `cosine_fast`), `::matrix` (`matvec`, `matvec_t`, `gemm_small`), `::elem` (`exp`, `tanh`,
  `sigmoid` scalar canonical + `*_slice` dispatched, `softmax_masked`), `::topk`, and
  `AlignedF32` (64-byte aligned buffer, safe API; kernels use unaligned loads so alignment is
  never a precondition). Wrappers run the portable function inline below `min_len` and make
  one indirect call above it (CD-2).
- **`unsafe` containment** (CD-9): only `src/arch/` carries `#![allow(unsafe_code)]`;
  `#[target_feature]` functions are generated only by `kernel_impl!` (one token list drives
  attributes, `REQUIRES` and the trampoline). `xtask deps` rule 18 fails on `std::arch`,
  `core::arch`, `#[target_feature]` or detection macros outside `gorca-cpu/src/arch/` and
  `gorca-input-xkb`, and on `target-cpu=native` / `target-feature=+avx` in build files.

## 2. Numeric classes (ADR-0038 section 2.1)

`KernelClass::Exact` (bit-identical to portable; text kernels), `ExactOrder` (same order over
the same scores; `f32-topk`), `Bounded { max_ulp, max_abs }` (within `max_ulp` ULP of the
rounded f64 oracle **or** `max_abs` absolute difference). `KernelClass::within_bound` checks a
value against an f64 oracle; equivalence to `portable` is checked separately by the
differential tests. Bounded kernels are advisory (SOM, model inference/training) or used only
inside an exact-preserving screening wrapper (ADR-0038 NC-3, slice 0.8b2).

## 3. Kernel set

| Kernel id | Signature | Class / bound | Reference domain | `min_len` | Tiers |
|---|---|---|---|---|---|
| `f32-dot-fast` | `(&[f32], &[f32]) -> f32` | Bounded: 32 ulp / 1e-4 | `\|x\| <= 1`, len <= 4096 | 32 | AVX2+FMA, AVX2, AVX, SSE4.1, NEON |
| `f32-axpy` | `(&mut [f32], f32, &[f32])` | Bounded: 4 ulp / 4e-7 | `\|y\|,\|a\|,\|x\| <= 1` | 64 | AVX2+FMA, AVX2, AVX, SSE4.1, NEON |
| `f32-matvec` | `(&[f32] m×n, &[f32] n, &mut [f32] m, m, n)` | Bounded: 64 ulp / 1e-3 | entries <= 1, m,n <= 4096 | 256 elements | same |
| `f32-matvec-t` | `(&[f32] m×n, &[f32] m, &mut [f32] n, m, n)` | Bounded: 64 ulp / 1e-3 | same | 1024 elements | same |
| `f32-gemm-small` | `(&[f32] m×k, &[f32] k×n, &mut [f32] m×n, m, n, k)` | Bounded: 64 ulp / 1e-3 | entries <= 1, <= 64 | 256 outputs | same |
| `f32-exp` | `(&mut [f32])` | Bounded: 16 ulp / 1e-6 | all f32 | 32 | same |
| `f32-tanh` | `(&mut [f32])` | Bounded: 16 ulp / 1e-6 | all f32 | 32 | same |
| `f32-sigmoid` | `(&mut [f32])` | Bounded: 16 ulp / 1e-6 | all f32 | 32 | same |
| `f32-softmax-masked` | `(&mut [f32], &[bool])` | Bounded: 64 ulp / 1e-5; argmax exact | finite inputs | 32 | same |
| `f32-topk` | `(&[f32], k, &mut [(u32, f32)]) -> usize` | ExactOrder | NaN skipped | 64 | AVX/SSE intrinsics, NEON body |
| `f32-l2sq` | `(&[f32]) -> f64` | Bounded: abs <= 1e-9 | `\|x\| <= 1`, len <= 4096 | 32 | same |

Rules shared by all: the portable function is fixed-order safe Rust (NC-2); dimension
mismatches fail closed (no-op, output untouched; mask shorter than scores is a no-op); NaN and
infinities are documented per kernel and tested; `AlignedF32` is never required. `f32-gemm-small`
is deferred by ADR-0038 Q-C5 unless the 0.8b3 profile shows batch cost; its implementations
exist so the profile can measure it. `f32-cosine-fast` is an advisory composition of `dot` and
`l2sq` in `vector`; the canonical cosine remains `gorca_vector::cosine` (unit-normalised in f64).

## 4. Tiers

- **x86_64**: portable (baseline SSE2, autovectorised by rustc where the loop allows) ->
  `sse41` -> `avx` -> `avx2` -> `avx2_fma` (preferred; FMA is a separate requirement, never
  implied by AVX2). `dot`, `axpy`, `matvec`, `gemm_small`, `matvec_t`, `elem`, `softmax`,
  `topk`, `l2sq` all register the four x86 tiers; `dot`/`axpy`/`matvec`/`matvec_t`/`gemm` have
  hand `core::arch` intrinsics for the fast tiers and shared `#[inline(always)]` tier-2 bodies
  for the fallback tiers (objdump shows `ymm`/`xmm`; `xtask` rule 18 keeps the source split).
- **aarch64**: NEON/ASIMD is baseline; implementations require `Neon` (always detected, no log
  line) and use `core::arch::aarch64` intrinsics for `dot`/`axpy`/`matvec`/`matvec_t`; the
  other kernels use the shared tier-2 bodies compiled with NEON. Not measured locally (no
  aarch64 std in the project toolchain); CI has a manual `qemu-aarch64` job (see section 8).
- **AVX-512 / AVX10.1**: detected and listed, but **no kernel has an AVX-512 or AVX10.1
  implementation**. ADR-0027 section 2.6 / ADR-0038 Q-C1 keep them conditional on a measured
  p99 end-to-end win on real hardware and no loss on AVX2 hosts. The manual SDE job runs
  `-skx`/`-icx` equivalence so a future implementation can be validated.
- **Dispatch overhead (CD-B0)**: `f32-dot-fast` through the table on 8 floats measured 1.98-2.28 ns
  vs 1.36-1.64 ns inline portable across runs (gate <= 3 ns p99). Wrappers bypass the table below `min_len`.

## 5. Deterministic elementary functions (NC-4)

Canonical specification in `src/defs/f32_elem.rs`; no libm call. Coefficients (f32):

- `exp(x)`: range reduction `x = k ln2 + r`, `k = round_half_away_from_zero(x / ln2)` with
  `LN2_HI = 0.69314575` (`0x3f317200`) and `LN2_LO = 1.4286068e-6` (`0x35bfbe8e`);
  `r = (x - k*LN2_HI) - k*LN2_LO`; degree-6 Taylor
  `1 + r*(1 + r*(1/2 + r*(1/6 + r*(1/24 + r*(1/120 + r*(1/720))))))` (`E0=1`, `E1=1`,
  `E2=0.5`, `E3=1/6`, `E4=1/24`, `E5=1/120`, `E6=1/720`); `2^k` from exponent bits for
  `k in [-126, 127]` and two normal powers in the subnormal tail; overflow at `x > 88.72284`,
  underflow (0) at `x < -103.97208`.
- `tanh(x)`: for `|x| < 0.5`, `x*(1 + x^2*(-1/3 + x^2*(2/15 + x^2*(-17/315 + x^2*(62/2835 +
  x^2*(-1382/155925 + x^2*(21844/6081075)))))))`; for `0.5 <= |x| <= 9`,
  `sign(x)*(1 - 2/(exp(2|x|)+1))`; beyond 9, `±1`; `±inf -> ±1`.
- `sigmoid(x)`: `e = exp(-|x|)`; `1/(1+e)` for `x >= 0`, `e/(1+e)` for `x < 0`.

Tests sample a dense grid plus specials against an f64 oracle within the declared bound, check
the deterministic golden bits (`exp(0)=1.0`, `exp(1)=0x402df854`, `exp(-1)=0x3ebc5ab2`,
`tanh(1)=0x3f42f7d6`, `sigmoid(1)=0x3f3b26a8`, `sigmoid(-1)=0x3e89b2b1`), and hash a canonical
byte stream (portable dot + scalar elem over a fixed fixture) in every disable-profile CI job
(`canonical_profile_bytes_are_independent_of_disable_list`, digest `0xe92414c117630dfb`).
Training/checkpoints use the scalar canonical functions; inference may use the dispatched
slice kernels (the AVX2 softmax uses the same polynomial and operation order, no FMA).

## 6. Adding a kernel (recipe)

1. Write `src/defs/<kernel>.rs`: portable specification (safe Rust, fixed order), shared tier-2
   body if needed (`#[inline(always)]`), `kernel_spec!` with `id`, `min_len`, `class`, `impls`
   list selected by `cfg(target_arch)`, and unit tests over runnable implementations: lengths
   0..=130, alignments 0..=64, tails, realistic sizes, NaN/inf/zero/denormal, f64-oracle bound
   (or exact order), proptest cases.
2. Write `src/arch/<kernel>_x86.rs` (and `neon_f32.rs` on aarch64) with `kernel_impl!` modules:
   one token list per implementation drives `#[target_feature]`, `REQUIRES` and the trampoline;
   every load/store is unaligned (`loadu`/`ld1`) with a `// SAFETY:` proof from slice bounds.
3. Add the field in `declare_kernels!` (`src/table.rs`) and the safe wrapper in `vector`,
   `matrix`, `elem` or `topk` (threshold + `kernels()` call; portable inline below `min_len`).
4. Export the spec and portable function from `gorca_cpu::specs` for tests/benches.
5. Add a bench group in `benches/kernels.rs` (portable + each tier at realistic sizes), run it
   in release on the reference machine, and add measured factors to `hints.toml`.
6. Extend `tests/f32_api.rs` (or the kernel's own tests) and run `cargo test -p gorca-cpu`
   normally and with `GORCA_CPU_DISABLE=all`, `avx2`, `avx2,fma`, `avx2,fma,sse4.1`.
7. Run the gates: `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo test`, `cargo xtask deps` (rules incl. 17), `strings`, `legacy`.

The 2^k resolver test (`table.rs::resolver_over_all_feature_masks`) and the report tests pick
up the new kernel automatically; a kernel whose implementation is never selected fails.

## 7. Metrics and validation

- CD-T5: resolver over all 2^k feature masks per kernel (auto-covered).
- CD-T1: differential unit/proptest tests per kernel in `src/defs/*.rs`; exhaustive lengths
  0..=130 and alignments 0..=64; 512-4096 proptest cases per test, each across every runnable implementation. The fuzz target
  `cpu_f32_equiv` (ADR-0038 section 2.6) is not added in this slice; the proptest suites run in
  every CI job.
- CD-T2/CD-T9: `GORCA_CPU_DISABLE=all` workspace shards in the CI tests matrix; canonical bytes
  digest asserted in every job of `cpu-matrix`.
- CD-T8 (exact-preserving screening): implemented in 0.8b2 in `gorca-vector` (public
  `knn_screen_exact`, `ExactF32` blocked-SoA screen) and `gorca-content` (`knn_fused` and
  semantic-alt screening). The screening fast path runs only when the resolved kernel is
  non-portable; under `GORCA_CPU_DISABLE=all` the canonical scan runs unchanged. Equivalence:
  near-tie/filter/mask canonical tests plus 10^5 fuzz cases per wrapper in release
  (`docs/reports/2026-12-23-asm-simd-engineer-block08b2.md` section 2). `vector::cosine_fast`
  remains advisory only.
- CD-B0: 2.28 ns worst observed through the table on 8 floats vs 1.64 ns inline (gate 3 ns).
- CD-B2/CD-5 and end-to-end: measured numbers are in
  `docs/reports/2026-12-23-asm-simd-engineer-block08b.md`. Honest summary: dot 14.9x, matvec
  ~7.5x, gemm ~5.3x, l2sq ~5.4x, softmax ~5.8x (AVX2), topk ~5.5x at 10k (2.2x at 1024),
  tanh ~4.0x, sigmoid ~2.1x, exp ~1.9x at 1024. `axpy` and `matvec-t` are memory-bound against
  a portable body that rustc already autovectorises with SSE2 (axpy 1.0-1.15x; matvec-t
  2.1-2.2x at 64x64 and 8x512, ~1.4x at 64x384; its SSE4.1 64x384 body was 0.97x in the noisy
  verification run). They stay in the table under the owner's hardware-aware directive; neither
  meets the 2x CD-B2 gate for every size. In 0.8b2 `f32-matvec-t` gained an `n == 8`
  four-accumulator register path for the blocked-SoA screen (10k v1 scan ~12% better than
  portable; 100k memory-bound neutral), and `f32-dot-fast` powers fused/semantic screening
  (fused 10k ~2.6-2.9x, semantic-alt ~2.2x, CB-6 10k p99 ~0.95 ms; see the 0.8b2 report).

## 8. CI matrix

`.github/workflows/ci.yml`:

- `check`: existing format/clippy/rules/workspace tests, plus **`GORCA_CPU_DISABLE=all cargo
  test --workspace --locked`** (CD-T2).
- `cpu-matrix`: matrix over `GORCA_CPU_DISABLE` = `""`, `all`, `avx2`, `avx2,fma`,
  `avx2,fma,sse4.1`, running `cargo test -p gorca-cpu --locked`. Each job asserts in
  `tests/f32_api.rs` that every resolved choice respects the enabled set and that `all` is
  entirely portable; the intermediate profiles exercise SSE4.1/AVX/AVX2 fallbacks on the
  runner's detected features. `Enabled::restrict` tests additionally call every tier the host
  can run regardless of the profile.
- `cpu-sde` (manual, `workflow_dispatch` input `cpu_sde`): runs `gorca-cpu` tests under Intel
  SDE `-nhm`, `-hsw`, `-skx`, `-icx` via `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER`. Q-C4:
  if the runner has no SDE (`SDE64`, default `sde64`) the job fails with an explicit message
  and no coverage is claimed.
- `cpu-qemu-aarch64` (manual, input `cpu_qemu`): cross-compiles and runs `gorca-cpu` tests for
  `aarch64-unknown-linux-gnu` under `qemu-aarch64` (`gcc-aarch64-linux-gnu`). Not run in this
  slice; NEON is not claimed as measured.
- Perf reference job, hints freshness and the full CD-B1 PX-7 v3-vs-default measurement are
  0.8b3 (perf-engineer); no timing gate runs on shared runners. A caller-bench v3 build was
  measured in 0.8b2 (mixed/within noise; no v3 ticket justified; see 0.8b2 report).

## 9. Open items after 0.8b2

- **CD-P** (profile first) and **CD-B1** (full PX-7 v3 build measurement) remain open/partial:
  the final 0.8.0 gate run `gates-20261223T184002Z-TAZPkX` records CD-T1/T2/T8 pass,
  CD-B1/bench partial and CD-P open (caller bench host vs `GORCA_CPU_DISABLE=all`: fused 10k
  0.670/1.261 ms, 100k 9.375/12.762 ms, semantic alt 10k 0.700/1.269 ms); portable CB-6 fused
  scan met the 10k budget (2.484 ms p99 pass) but missed the 100k 20 ms budget (21.062 ms p99;
  host 10.353 ms pass; isolated rerun 13.49 ms pass), disclosed; the 0.8b2 caller-bench v3
  comparison is partial evidence only.
- **0.8b2 callers landed**: `gorca-vector` (`knn_screen_exact`, `ExactF32` blocked-SoA
  screening with `f32-matvec-t`, canonical rescore) and `gorca-content` (`knn_fused`,
  `semantic_alternative` with per-view `f32-dot-fast` screening and Q16 near-zero guard).
  `gorca-features` stays scalar (hashing, ADR-0038 section 2.4); `rank_related_v2` full lists
  stay canonical. Equivalence is proved by bit-identical canonical tests, Python goldens and
  10^5 release fuzz cases; see the 0.8b2 report. `f32-gemm-small` remains deferred by Q-C5.
- **0.8b3 admission**: `f32-gemm-small` stays deferred (Q-C5) until the profile shows batch
  cost; `axpy` CD-B2 status is documented above; no AVX-512/AVX10.1 impls until p99 evidence
  (Q-C1).
- **CD-W audit**: CD-W1/W2 are already implemented in `crates/gorca-plugin-host/src/cache.rs`
  (cache key uses `precompile_compatibility_hash`, failed deserialize is a miss); CD-W5 (fuel
  calibration fingerprint) is unverified. ADR-0027 section 15/12 refresh is pending (no ADR
  edits in 0.8b1).
- **Fuzz target** `cpu_f32_equiv` and SDE/qemu CI runs remain to be added/verified; aarch64
  code was not compiled locally (project toolchain has x86_64 targets only). The 0.8b2
  screening fuzz tests cover vector/fused wrappers; they do not replace the kernel fuzz target.
  `crates/gorca-cpu/proptest-regressions/defs/f32_matvec.txt` must be kept/committed.
- **`gorca --version --verbose`** prints `Active::describe()`, which now includes each kernel's
  class (`kernel <id>: <impl> [<class>]`); no daemon change was needed (there is no `gorca doctor`
  command). User-facing behaviour and limits are summarised in
  [`docs/user-guide/adaptive-layers.md`](../user-guide/adaptive-layers.md#compute-layer-and-cpu-dispatch)
  and the settings reference [`docs/config-reference.md`](../config-reference.md#compute-layer-and-cpu-overrides).
