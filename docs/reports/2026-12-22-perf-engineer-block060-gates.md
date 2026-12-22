# Block 0.6.0 representation performance evidence (R-6, R-8, perf-engineer)

Date: 2026-12-22 (UTC run 11:57:51–11:58:38; local 14:57). Status:

- **R-6 hot-path non-interference: PASS** — all latency budgets, Core key→speech
  non-interference (Δp99 target ≤ 0.2 ms met), Reader occupancy, alerts and stop passed.
- **R-8 memory: PARTIAL / PASS WITH CAVEATS** — the logical `FeatureStore` 96 MiB
  cap, deterministic cap enforcement, LRU eviction/soak, flag-off zero and
  privacy/no-persistence pass. Two caveats are measured honestly below:
  (1) physical process RSS/VmHWM at the logical 96 MiB cap is ~124.5 MiB
  (+~28.5 MiB allocator/`Arc`/map overhead), with ~124.5 MiB retained after drop;
  (2) a live-source related index cannot fill the 96 MiB store because
  `DEFAULT_MAX_NODES = 50,000` truncates the scope snapshot (worst-case measured
  50,000 entries = 54.8 MB store / 64.8 MB accounted). The direct
  `FeatureStore` test fills the full 96 MiB cap.

No production code was changed. New measurement-only files:

- `tests/harness/representation/perf/run_perf.py`, `run_perf.sh`
- `crates/gorca-testkit/tests/representation_perf.rs` (separate new test target;
  shared `representation_gates.rs`, `representation_core.rs` and
  `accesskit_support` were not edited)
- Result runs under `docs/reports/2026-12-22-perf-engineer-block060-gates/`

## Artifacts (all runs kept, never overwritten)

| Run | Purpose | Result |
|---|---|---|
| `run-20261222T115751Z-a3f90d/` | **Final run** (includes p50/p95/p99 summaries) | all planned checks pass; `results.json`, `conditions.json`, `build.log`, per-test logs |
| `run-20261222T115620Z-cdfc65/` | Clean repeat before summary fields were added | all planned checks pass; reproducer for cross-run variance |
| `run-20261222T115411Z-1fe8de/` | First harness attempt (kept, labelled) | Not a runtime regression: harness evaluator had a 10 µs occupancy-delta threshold (measured +10.7 µs while loaded p99 was 20.2 µs < 100 µs); the rebuild test retained a local `reply_b` `Arc` across build C, creating an artificial +40.9 MiB jump. Both were fixed in the harness; final run is clean. |

Commands:

```text
. ./env.sh
cargo test --release -p gorca-testkit --test representation_perf --no-run
python3 tests/harness/representation/perf/run_perf.py
```

Each scenario runs in its own release process via
`cargo test --release -p gorca-testkit --test representation_perf -- --ignored --exact --nocapture --test-threads=1 <test>`.
All tests use public crate APIs and in-process fixtures; they do not touch the
live desktop, AT-SPI bus or any session.

## Conditions (honest host labels)

- Kernel `7.3.4+deb13-amd64`, x86_64, 16 logical CPUs, governor `powersave`
  throughout, `bench/b1/quiet-host.sh` **absent** (`quiet-host.sh` not used).
- Shared live host: loadavg 1m ranged ~1.4–2.8 (start `1.37 / 2.65 / 2.91`,
  end `1.41 / 2.49 / 2.84`); 5m/15m ~2.5–2.9; `MemAvailable` ~20.1–20.3 GiB (21.1–21.3 million KiB);
  memory pressure some avg10 0.00; CPU pressure some avg10 0.00–0.02.
  Per-test load before/after is recorded in each `results.json` entry.
- No concurrent cargo/rustc at runner checks (`cargo_concurrency_check` empty);
  release build of the perf target took 28.9 s. Git head `20331c54…`, dirty
  shared worktree (205 paths; includes other agents' in-flight files).
- Metric scope caveat: R-6 key→speech is the in-process Core hot path
  (`ReaderSenders.key` send → `SpeechOut::submit` timestamp), excluding the
  Wayland/AT-SPI input lane and SSIP transport. It directly tests representation
  isolation from the Reader path (M-1 gorca-side bound 15 ms).

## R-6 performance budgets (release, single process per test)

### R-4/R-5/R-9 latency budgets (also re-measured here)

| Metric | n | p50 | p95 | p99 / max | ADR limit | Result |
|---|---:|---:|---:|---:|---:|---|
| Field overlay 10k | 120 | 0.581 ms | 0.594 ms | p99 0.656 ms | ≤1 ms p99 | PASS |
| Field overlay 100k | 120 | 5.012 ms | 5.514 ms | p99 6.057 ms | ≤10 ms p99 | PASS |
| Cold field 10k | 20 | 1.915 ms | 1.952 ms | p99 1.955 ms | ≤50 ms p95 | PASS |
| Cold field 100k | 20 | 18.970 ms | 19.940 ms | p99 20.281 ms | ≤200 ms p95 | PASS |
| Worker field 10k | 5 | 0.827 ms | 1.595 ms | p99 1.595 ms | context | PASS |
| Worker field 100k | 5 | 9.284 ms | 13.741 ms | p99 13.741 ms | context | PASS |
| Related exact scan 10k | 10 | 0.254 ms | 0.818 ms | p99 0.818 ms | ≤1 ms p99 | PASS |
| Related exact scan 100k | 10 | 5.384 ms | 6.070 ms | p99 6.070 ms | ≤10 ms p99 | PASS |
| Warm related query | 100 | 0.216 ms | 0.248 ms | p99 0.432 ms | ≤30 ms p99 | PASS |
| Cold related 2k build | 12 | 59.014 ms | 65.718 ms | p99 65.718 ms | ≤400 ms p95 | PASS |
| Encode short text block | 2000 | 6.652 µs | 6.931 µs | p99 7.553 µs (max 25.43 µs) | ≤50 µs p99 | PASS |
| Warm `info.coverage` | 40 | 0.028 ms | 0.112 ms | p99 0.127 ms | ≤5 ms p99 | PASS |
| Warm `browse.coverage_alternative` | 20 | 0.026 ms | 0.035 ms | p99 0.037 ms | ≤5 ms p99 | PASS |
| Warm `browse.coverage_list` open | 40 | 0.025 ms | 0.035 ms | p99 0.081 ms | ≤15 ms p99 | PASS |
| Cold chooser page resolve/fail | 1 | — | — | 0.496 ms | ≤250+5 ms | PASS |

Field counts match intended fixtures: 10k=10,000 nodes/19,998 edges;
100k=100,000 nodes/199,998 edges. Related 2k index: 2,001 entries,
2,594,280 accounted bytes. R-9 scan 100k passed here at 6.07 ms on a lighter
host (loadavg ~1.5–2.6); the earlier test-engineer gates run under load recorded
14.948 ms, so load labels matter. R-9 quality (e.g. ru P@5 0.5733 < 0.60 in the
earlier gates run) is not part of this perf run and remains a test-engineering
gate risk.

### R-6 Core hot-path non-interference (M-1 path)

Release `Core::new(CoreConfig::default()).with_speech(...).with_representation(runtime, rx)`;
background load is the real supervised representation worker running related builds
with vector encoding on the Tokio blocking (“cpu”) pool. 3 interleaved rounds ×
250 samples/arm (2 ms pacing between keys); 750 samples/arm.

| Arm | p50 | p95 | p99 | max | n |
|---|---:|---:|---:|---:|---:|
| Baseline (no builds) | 0.0259 ms | 0.1306 ms | **0.1697 ms** | 0.2272 ms | 750 |
| Loaded (representation builds on cpu pool) | 0.0264 ms | 0.1403 ms | **0.1954 ms** | 0.4113 ms | 750 |

- Loaded − baseline p99 = **+0.0257 ms** (abs Δ 0.0257 ms; target ≤0.2 ms,
  ceiling ≤0.5 ms). Both p99 values are far below 15 ms.
- Background load actually ran during all loaded rounds: 11 / 10 / 11 related
  builds completed per round (10–11 `related_builds` deltas), 0 failed.
- Repeat clean run (`run-20261222T115620Z-cdfc65`) had baseline p99 0.1707 ms,
  loaded p99 0.1649 ms, abs Δ 0.0058 ms — confirms target with variance across
  runs.
- Alerts/stop during loaded mode: Core announcement `PERF ALERT: build in
  progress` spoke in 0.0429 ms; `InputNotice::ModifierStuck(0xff63)` alert
  `Insert stuck, tap Insert` spoke in 0.0262 ms; `speech.stop` produced no
  speech, notified the speech epoch in 0.0061 ms, and the next key still spoke.

### R-6 Reader occupancy/alerts/stop (direct `Reader::handle`, CPU time)

500 samples per message/arm after a 50-sample warmup; background related builds
ran on the cpu pool (started 1→12, completed 0→11, 0 failed) during the loaded arm.

| Message | Arm | p50 | p95 | p99 | max | n |
|---|---|---:|---:|---:|---:|---:|
| `info.time_date` key | baseline | 2.490 µs | 11.901 µs | **14.442 µs** | 19.405 µs | 500 |
| `info.time_date` key | loaded | 3.595 µs | 10.783 µs | **12.712 µs** | 15.180 µs | 500 |
| Input alert | baseline / loaded | 1.133 / 1.212 µs | 3.216 / 3.142 µs | 3.798 / 4.010 µs | 5.18 / 6.52 µs | 500 |
| `speech.stop` key | baseline / loaded | 0.734 / 0.776 µs | 1.251 / 1.299 µs | 1.487 / 1.574 µs | 1.55 / 1.82 µs | 500 |

- Key p99 delta = **−1.730 µs**; both arms well below the 100 µs Reader
  occupancy budget. Functional checks: input alert spoke 500/500 in both arms;
  stop was silent 500/500 in both arms; announcement speaks 3/3 baseline and
  3/3 loaded (direct Reader fair-queue throttles notice without speech-completion
  feedback; the Core announcement path is verified in the hot-path test above).
- Repeat run (`run-20261222T115620Z-cdfc65`): key p99 baseline 14.449 µs, loaded
  12.347 µs (Δ −2.102 µs); 500/500 alerts and stops in both arms.

**R-6 verdict: PASS** (all absolute bounds, Δp99 target, occupancy, alerts/stop).

## R-8 memory, full 96 MiB cap, eviction/soak, privacy

### Direct `FeatureStore` full 96 MiB cap

Release process, 3 cycles × 100,000 insert attempts of unique 256-dim vectors
(1,092 charged bytes/entry: 1,024 payload + 64 entry overhead + 4 posting) with
each accepted entry acquired/pinned, then an LRU soak without acquires.

| Measurement | Value |
|---|---:|
| Budget (`DEFAULT_STORE_BUDGET`) | 100,663,296 B (96 MiB) |
| Charged bytes at cap | 100,662,744 B (552 B under budget) |
| Entries / inserted / rejected | 92,182 / 92,182 / 7,818 |
| `partial` after cap | true |
| Deterministic across 3 cycles (bytes/len/inserted/rejected/partial) | true |
| Pinned cycles live RSS | 124.32 / 124.52 / 124.52 MiB |
| Pinned cycles live VmHWM | 124.33 / 124.52 / 124.52 MiB |
| Cycle HWM delta vs start (start 4.45 MiB) | 119.88 / 120.07 / 120.07 MiB |
| RSS after drop (3 cycles) | 124.52 / 124.52 / 124.52 MiB (allocator retention) |
| Last-cycle RSS growth | 0.00 MiB |
| LRU soak (150,000 inserts) | max bytes 100,662,744 ≤ budget; len 92,182; 57,818 evictions; `partial=false`; 65.87 ms; RSS +5.84 MiB on retained heap |
| End RSS / HWM after LRU | 130.68 / 130.68 MiB |
| Flag off (`RepresentationRuntime::off()`) | enabled false, related false, all counters zero |
| Privacy | fds 4→4, no new fds; XDG dirs 0→0 entries; Debug has no canary; `FeatureStore { entries: 92182, bytes: 100662744, partial: true, .. }` |

**Finding:** logical accounting enforces the 96 MiB cap exactly and deterministically,
with bounded soak behavior, but physical RSS/VmHWM is ~124.5 MiB at the logical
cap (+28.5 MiB, ~30%) due to allocator/`Arc`/postings-map overhead not charged in
`FeatureStore` bytes. After drop, glibc retains ~124.5 MiB (RSS does not return
to baseline, though repeated cycles do not grow). If the 96 MiB R-8 budget is
intended as process RSS rather than logical store bytes, this is a real overrun.

### Full related build and warm rebuild (live-source path)

Full corpus requested: 60,000 unique text blocks. Because production
`FieldParams::v1()` uses `DEFAULT_MAX_NODES = 50,000`, the document snapshot is
deterministically truncated to 50,000 nodes, so the related index is
`partial=true` due to snapshot truncation, **not** store-cap exhaustion:

| Measurement | Value |
|---|---:|
| Index vector entries | 50,000 |
| Store bytes (`store_bytes()`) | 54,799,224 B (52.26 MiB) |
| Accounted bytes (`bytes()`) | 64,802,008 B (61.80 MiB) |
| Within 96 MiB store / accounted | true / true |
| Build time (measurement deadline extended to 120 s) | 1,556.1 ms |
| Cached ready / complete accepted / failures | true / true / 0 |
| RSS after fixture → after index | 40.33 → 124.58 MiB (Δ +84.25 MiB) |
| VmHWM delta | +84.26 MiB |
| RSS after `clear` | 74.58 MiB |
| Privacy | canary absent from Debug/counters; fds 10→10, no new fds; XDG 0→0; `SessionKey(..)` |

Warm rebuild/soak (30,000 blocks, three consecutive full builds A→B→C on the same
runtime, measurement deadline extended to 120 s):

| Build | Entries | Store bytes | Accounted bytes | Build ms | Cached ready | RSS after (MiB) | RSS/HWM delta (MiB) |
|---|---:|---:|---:|---:|---|---:|---:|
| A | 30,001 | 32,880,320 | 38,882,280 | 944.2 | true | 73.76 | +51.24 / +51.25 (vs fixture 22.52) |
| B | 30,001 | 32,880,320 | 38,882,280 | 934.9 | true | 74.69 | +0.93 / +0.92 (vs A) |
| C | 30,001 | 32,880,320 | 38,882,280 | 941.8 | true | 74.69 | 0.00 / 0.00 (vs B) |

- `warm_a_after_b_request` = `Missing`: requesting B reserves the 96 MiB budget
  and evicts warm A before B builds, so there is **no double-index peak**
  (rebuild HWM delta only +0.92 MiB; C +0.00 MiB). After `clear`, RSS 44.68 MiB.
- Counters: `related_builds=3`, `related_failures=0`; privacy checks pass
  (fds 10→10, XDG 0→0, canary absent, `SessionKey(..)`).
- **Limitation:** under the production 50,000-node snapshot cap, a related index
  cannot fill the 96 MiB store; 50,000 entries measured 54.8 MB store / 64.8 MB
  accounted. The 96 MiB cap behavior is verified directly on `FeatureStore`; a
  full 96 MiB *related* store test would require a test-only raised node cap or a
  lowered store budget.
- **Deadline note:** production `RELATED_BUILD_DEADLINE` is 800 ms. Cold 2k is
  65.7 ms p95 (passes), but 30k rebuilds (~935–944 ms) and the 50k full build
  (1,556 ms) exceed 800 ms when measured with an extended deadline. Normal
  target-size scopes are fine; oversized live documents would time out rather
  than return partial/full data.

**R-8 verdict: PARTIAL** — logical 96 MiB cap, deterministic enforcement,
eviction/soak, flag-off zero and privacy/no-persistence **PASS**; physical
RSS/VmHWM ~124.5 MiB at the logical cap and the unreachable full-96 MiB related
store path are recorded as caveats/risks.

## Privacy / no-persistence summary

- No new file descriptors in any R-8 scenario (FeatureStore 4→4, related full
  10→10, related rebuild 10→10); no sockets opened.
- XDG config/state/cache/data dirs remained empty (0→0 entries) for every test.
- Canary `PERF-R8-CANARY-7f3a91` absent from `Debug` output, counters and extra
  counters; `SessionKey` Debug is `SessionKey(..)`; `RepresentationRuntime::off()`
  reports enabled false and all counters zero.

## Open risks / follow-ups

1. **Physical vs logical 96 MiB**: clarify whether ADR-0036 R-8's "6c store
   ≤ 96 MiB" is logical accounting or process RSS. Measured logical bytes are
   552 B under budget, but live RSS/VmHWM are ~124.5 MiB (+~28.5 MiB overhead)
   and RSS stays ~124.5 MiB after drop. If RSS-bound, account allocator/`Arc`/
   postings-map overhead or change storage.
2. **Related 96 MiB reachability**: production related builds are node-capped at
   50,000, so the 96 MiB related-store cap is not reachable via a live source;
   long-document builds also exceed the 800 ms related build deadline at
   30k–50k blocks. Consider whether `DEFAULT_MAX_NODES` / related deadline should
   be raised/tested or explicitly documented as a scope-bound.
3. **R-9 quality/load sensitivity**: R-9 scan 100k passed at 6.07 ms here but
   failed at 14.95 ms under a loaded earlier gates run; ru P@5 0.5733 < 0.60
   remains a test-engineering gate risk outside this R-6/R-8 measurement.
4. **M-1 end-to-end scope**: the R-6 key→speech probe is in-process Core side;
   no live Wayland/AT-SPI/SSIP end-to-end rerun in this task. Quiet host absent,
   governor powersave, shared host loadavg ~1.4–2.8.
5. **R-8 field snapshot/cache32**: the ~28 B/node + 17 B/edge snapshot model and
   the 32 MiB field cache were not separately re-measured here; prior R-4/R-10
   gates and unit tests cover field behavior. The 96 MiB FeatureStore direct
   test is the full-cap evidence requested for this gap.
