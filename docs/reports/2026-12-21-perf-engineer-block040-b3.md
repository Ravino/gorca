# Block 0.4.0 Braille — slice 0.4d B1–B3 measurement (perf-engineer)

Date: 2026-12-21 (official run #1 19:06–19:08 MSK; B1 decomposition profiled
19:14–19:15 MSK; official rerun #2 after ADR-0009 §6.6 19:37–19:38 MSK;
final rerun #3 after review fixes 19:57–19:58 MSK). Status: **all three runs
retained; final after-review run passes all B1/B2/B3 gates and 14/14
functional checks**; earlier debug smoke/baseline captures and decomposition
evidence kept and labelled below.

## Deliverables

- `tests/harness/braille/perf/run_perf.py` — entry point (modes `helper`,
  `daemon`, `all`); re-execs inside `tests/harness/braille/bin/braille-ns.sh`
  (private user+mount+network namespace, private loopback, tmpfs over
  `/var/lib/BrlAPI`, unique `/tmp/gorca-brl.*`; never touches the live
  desktop, a11y bus, system brltty.service, speech services or audio).
- `tests/harness/braille/perf/helper_perf.py` — helper-boundary B1/B2/B3
  scenarios against the real `gorca-braille-helper`, private brltty `vr`
  driver and virtual display peer.
- `tests/harness/braille/perf/daemon_perf.py` — real `gorca` daemon
  end-to-end in a nested private AT-SPI session (`run-isolated.sh --hold` with
  `GORCA_HARNESS_RTKIT=0`, `fakeapp.py`, `fake_mutter.py`, mock SSIP, virtual
  `vr` peer, real helper).
- `tests/harness/braille/perf/helper_proxy.py` — transparent timestamping
  proxy for protocol v1; records frame timestamps without altering payloads.
- `tests/harness/braille/perf/perf_stats.py` — p50/p95/p99/max/min/mean
  (linear interpolation), environment capture and non-overwriting JSON
  reports.
- `tests/harness/braille/perf/b1_profile.py` — diagnostic B1 path
  decomposition harness (needs the temporary stage marks listed below; it
  does not change production behaviour and is not part of the normal perf
  entry point). `daemon_perf.py` Rig only forwards `GORCA_B1_TRACE` /
  `GORCA_B1_TRACE_OUT` when that variable is set.
- Raw official JSONs (run #1 at results root; run #2 §6.6 in
  `rerun-6.6-20261221T193728/`; final run #3 in
  `final-review-6.6-20261221T195707/`), retained smoke/baseline JSONs and B1
  decomposition JSON/TSV evidence:
  `docs/reports/2026-12-21-perf-engineer-block040-b3-results/`.
- Existing functional harness (test-engineer) untouched; 14/14 checks pass
  with the release helper (`functional-harness-14-checks-release-official.json`).

## Official run conditions

- Kernel `Linux 7.3.4+deb13-amd64`, 16 CPUs, governor `powersave` (cpu0 and
  cpu8 sampled; all policies powersave).
- Shared host with the live desktop running; loadavg at official runs:
  helper 19:06:52 `3.22 / 3.17 / 2.83`, daemon 19:07:15 `2.12 / 2.92 / 2.76`;
  `/proc/pressure/memory` some avg10 0.00. No other cargo builds running.
- **Quiet-host procedure unavailable:** `bench/b1/quiet-host.sh` is absent in
  this checkout (`bench/` contains only `m22a` and `parity`); no tuning script
  or note exists. Conditions (loadavg, governor, pressure, git HEAD/status)
  are recorded in every JSON report (`environment`).
- Binaries: `target/release/gorca` (built 19:06, profile release) and
  `target/release/gorca-braille-helper` (built 19:04, release), with the six
  reviewer fixes present. brltty 6.7, libbrlapi 0.8.6, liblouis 3.33.0.
- Sample counts: helper B1/B2 200, helper B3 5 reconnect iterations × 3
  event types; daemon B1 focus 200, B1 caret 200, B2 route 200, B3 L1 120
  baseline samples and 147 during-event samples, one of each reconnect event
  per run.

## Official run #1 (pre-§6.6) — release profile

Percentiles in ms (linear interpolation). Full raw sample arrays are in the
JSON reports.

### B1 — focus / caret stimulus -> matching vr dots (daemon end-to-end)

| Measure | n | p50 | p95 | p99 | max | target 5 ms | ceiling 15 ms |
|---|---|---|---|---|---|---|---|
| Focus stimulus -> vr dots | 200 | 5.90 | 6.37 | **6.49** | 7.20 | **FAIL** (p99 > 5) | **PASS** |
| Caret stimulus -> vr dots | 200 | 6.79 | 7.10 | **7.28** | 7.43 | **FAIL** (p99 > 5) | **PASS** |

Zero missing frames and zero cell mismatches (each frame matched the
calibrated cells for the target node/offset).

Helper boundary (real helper + private brltty + vr, 200 samples):

| Measure | n | p50 | p95 | p99 | max |
|---|---|---|---|---|---|
| Focus `Show` -> `Shown` ack | 200 | 0.051 | 0.323 | 0.428 | 2.348 |
| Focus `Show` -> vr dots | 200 | 1.066 | 1.114 | 1.200 | 2.241 |
| Caret `Show` -> `Shown` ack | 200 | 0.124 | 0.425 | 0.537 | 0.735 |
| Caret `Show` -> vr dots | 200 | 1.064 | 1.215 | 1.490 | 1.628 |

Translation/cache (helper `Show` -> `Shown` on a 64-scalar line, 200 samples):
uncached p50 0.243, p99 **0.431**, max 0.493; cached p50 0.026, p99 0.155,
max 0.186 — both below the expected 1 ms per frame.

### B2 — virtual Route injection -> re-braille (daemon, proxy timestamps)

| Measure | n | p50 | p95 | p99 | max |
|---|---|---|---|---|---|
| Gorca-side: helper `Route` -> daemon `Show` write | 200 | 0.281 | 0.493 | **0.592** | 0.657 |
| Route injection -> vr dots (end-to-end) | 200 | 36.553 | 37.367 | 37.719 | 37.849 |
| Route injection -> app `Text.SetCaretOffset` invoked | 200 | 35.959 | 36.845 | 37.176 | 37.360 |
| App SetCaret IPC after helper `Route` | 200 | 0.532 | 0.782 | 0.925 | 0.958 |

All 200 routed cells moved the app caret to the expected offset; 0 caret
mismatches, 0 missing re-braille frames.

- **B2 gorca-side gate: PASS** (p99 0.592 ms <= 5 ms target and <= 15 ms
  ceiling). App SetCaret IPC reported separately (p99 0.925 ms after the
  route reaches the daemon).
- End-to-end injection -> dots is dominated by brltty 6.7's virtual `vr`
  driver input delivery: raw Python `brlapi` oracle measured **19–40 ms** for
  `Route` lines independent of gorca; helper receives the route at p50
  36.14 ms in the helper harness. This is a platform/brltty finding, not
  gorca-side latency; the ADR B2 gorca-side target is met.

### B3 — L1 keypress -> SSIP SPEAK while reconnecting

| Measure | n | p50 | p95 | p99 | max |
|---|---|---|---|---|---|
| L1 baseline | 120 | 0.643 | 1.088 | **1.305** | 1.431 |
| L1 during reconnect events | 147 | 0.546 | 0.949 | **1.201** | 1.334 |
| Δp99 (event − baseline) | — | — | — | **−0.104** | — |

- **B3 L1 gate: PASS** (Δp99 −0.10 ms <= 0.5 ms).
- Reconnect (dots/Shown restored): unplug/replug **0.421 s**, brltty restart
  **1.020 s**, helper kill **0.127 s** — all <= 2 s (helper harness 5× each:
  max unplug 0.414 s, brltty 1.024 s, helper 0.006 s).
- Zero lost/stale speech: 268 keys sent, 268 one-character SPEAKs, order
  mismatches 0, missing 0, extra/stale 0; no other speech utterances. Daemon
  PID unchanged, zero daemon restarts.

## B1 decomposition profiling pass (diagnostic, post-official)

Purpose: decompose the B1 target miss without overwriting official evidence.
Release binaries, same private namespace/harness, direct helper (no proxy),
200 focus and 200 caret samples. Temporary source instrumentation used the
existing `gorca_rt::stage` lock-free monotonic-ns recorder (`CLOCK_MONOTONIC`,
capacity 16384, negligible overhead), enabled only by `GORCA_B1_TRACE`; the
trace was dumped on shutdown and correlated with the fake app's stimulus
timestamp and the `VrPeer` frame timestamps. All 200/200 samples matched on
both loops; zero missing frames or cell mismatches; every stage partition
sums to the total to rounding (~1e-15 ms). Raw host conditions of this pass:
kernel `7.3.4+deb13-amd64`, 16 CPUs, powersave governor, loadavg focus
`1.77 / 2.08 / 2.32`, caret `1.71 / 2.07 / 2.31` (`/proc/pressure/memory` some
avg10 0.00). Temporary marks were inserted in:
`gorca-dbus/src/drain/raw.rs` (D-Bus event receive),
`gorca-core/src/app_actor.rs` (focus/caret route to Reader),
`gorca-core/src/runtime.rs` (Reader receive, reprocess, timer arm, Braille
effect), `gorca-core/src/present/braille.rs` (presentation commit),
`gorca-braille-brlapi/src/service.rs` (`show` mailbox, driver pickup,
`send_show` encode/write, `Shown` receipt), and
`gorca-daemon/src/lib.rs` (trace enable/dump). All six production sources were
then restored and a clean release rebuild verified byte-identical to the
official binary (`sha256 14be072659eaac522b4079d323547ebc9ec527550f9693f0c54aa18e44289365`).
The trace-instrumented run is labelled diagnostic; official run #1 B1/B2/B3
numbers above remain its gate evidence (pre-§6.6), superseded for release by
official run #2 below.

Stage percentiles (ms, linear interpolation; stages partition
stimulus -> vr dots end-to-end):

| # | Stage | Focus p50 | Focus p99 | Caret p50 | Caret p99 |
|---|---|---|---|---|---|
| 1 | Stimulus emit -> D-Bus signal receive (drain) | 0.041 | 0.230 | 0.109 | 0.412 |
| 2 | Drain -> app actor routes focus/caret to Reader | 0.020 | 0.096 | 0.029 | 0.206 |
| 3 | App route -> Reader lane receives message | 0.013 | 0.117 | 0.010 | 0.158 |
| 4 | **Reader settle/coalesce hold incl. timer wake** | **5.162** | **5.624** | **6.076** | **6.224** |
| 5 | Reader reprocess + presentation build | 0.037 | 0.097 | 0.012 | 0.044 |
| 6 | Presentation commit -> BrailleOut mailbox push | 0.022 | 0.057 | 0.007 | 0.019 |
| 7 | Braille mailbox -> driver pickup | 0.024 | 0.057 | 0.023 | 0.229 |
| 8 | Driver pickup -> `send_show` encode start | 0.003 | 0.007 | 0.002 | 0.005 |
| 9 | `Show` encode + helper stdin write | 0.008 | 0.019 | 0.005 | 0.014 |
| 10 | Helper `Show` -> daemon receives `Shown` ack | 0.115 | 0.318 | 0.098 | 0.665 |
| 11 | `Shown` receipt -> vr dots frame timestamp | 0.089 | 0.198 | 0.090 | 0.337 |
| — | **Total stimulus -> vr dots** | **5.552** | **6.140** | **6.617** | **7.432** |

Max totals: focus 6.219 ms, caret 7.455 ms. Extra helper write -> vr dots
p99: focus 0.480 ms, caret 0.806 ms. Stage 11 is a residual/race bucket:
the helper sends `Shown` after issuing the BrlAPI write, so the vr frame can
be observed before the ack (caret 20/200 samples had a negative stage-11
value, min −0.287 ms; focus 1/200, min −0.018 ms); the direct write->vr
measurement above is the meaningful helper/brltty number. Reader
commit -> Braille effect p99 was ~0.056 ms focus / ~0.019 ms caret, and
effect -> mailbox push p99 ~0.0003 ms.

Dominant bottleneck: **intentional Reader coalescing holds waiting on Tokio
timers**, not D-Bus, message routing, presentation build, helper translation
or brltty. Non-hold gorca-side stages combined (total minus stage 4) have
p50 0.384 ms / p99 **0.939 ms** for focus and p50 0.536 ms / p99 **1.282 ms**
for caret.

- Focus: stage 4 p50 5.162 ms (~93% of total). B1's loop paces stimuli
  <20 ms apart, so every sample hits the rapid-focus path: cached focus +
  previous focus < `RAPID_FOCUS` 20 ms sets `STORM_HOLD` 4 ms
  (`crates/gorca-core/src/present/flow.rs:19,23,356-363`). Measured hold
  exceeds 4 ms by ~1.16 ms p50 / 1.62 ms p99: `sleep_until`
  (`crates/gorca-core/src/runtime.rs:3150-3152`) uses relative
  `tokio::time::sleep`, and Tokio's 1 ms timer wheel rounds the deadline up to
  the next slot plus OS wake latency.
- Caret: stage 4 p50 6.076 ms (~92% of total). Scripted `TextCaretMoved` has
  no preceding key, so `CaretState::Idle` stores the new offset as `held` and
  waits `HOLD` 5 ms for a possibly beating key (`crates/gorca-core/src/text/caret.rs:64,968,1337`);
  measured hold exceeds 5 ms by ~1.08 ms p50 / 1.22 ms p99 for the same timer
  reason. The immediate braille call at `text_step` (`text/mod.rs:565-566`)
  renders the old caret first (vr suppresses unchanged dots), then the timer
  presents the new offset.

Conclusion on the gap: it is **not** synthetic fake-app/D-Bus or brltty-vr
latency. Excluding the deliberate hold, the whole gorca path is sub-1.3 ms
p99 and helper + brltty adds ~0.2–0.8 ms p99. Without the hold the 5 ms
target is reachable in the gorca-side path; as currently structured the two
holds plus timer wake alone exceed it.

Optimization candidates (for an implementer/architect decision; no production
changes made here):

1. **Caret visual braille without speech hold (low/medium risk).** On an
   incoming caret message, render the braille line from the incoming offset
   immediately while retaining `held` for speech/key-correlation. Expected
   gain: removes ~5 ms hold -> caret p99 ~1.3–1.5 ms from the measured
   residual (well under 5 ms). Risks: double-frame/flicker and ordering with
   `SetCaret`/User requests; needs existing caret/EV-4 tests plus B1 rerun.
2. **Decouple braille focus from `STORM_HOLD` (medium risk).** Keep speech
   focus coalescing at 4 ms, but let braille show the latest focus on a
   shorter/leading edge (helper is latest-wins and storm coalescing can still
   bound helper traffic). Expected gain: removes ~4 ms hold -> focus p99
   ~1.0–1.5 ms. Risks: changes audited focus-storm/coalescing semantics and
   helper request rate under real storms; needs architect sign-off and storm
   regression tests.
3. **Timer overhead, secondary.** Replace relative `sleep` with absolute
   `tokio::time::sleep_until` to remove drift, but Tokio's 1 ms wheel
   rounding remains; this alone (~1 ms best case) cannot meet 5 ms while the
   holds stay. No helper/cache or brltty work is warranted: those stages are
   already ≤0.8 ms p99.

Alternative interpretation for B1: an isolated focus event more than 20 ms
after the previous one does not take `STORM_HOLD`; the harness intentionally
paces quickly, so the gate currently measures the rapid/storm-policy path.
This should be settled by the architect together with candidates 1–2.

## Gate summary — official run #1 (pre-§6.6)

| Gate | Target | Ceiling | Result |
|---|---|---|---|
| B1 focus | p99 <= 5 ms | 15 ms | **ceiling PASS, target FAIL** (p99 6.49 ms) |
| B1 caret | p99 <= 5 ms | 15 ms | **ceiling PASS, target FAIL** (p99 7.28 ms) |
| B2 route -> re-braille (gorca side) | p99 <= 5 ms | 15 ms | **PASS** (p99 0.59 ms; app IPC p99 0.93 ms) |
| B3 L1 Δp99 | <= 0.5 ms | — | **PASS** (−0.10 ms) |
| B3 reconnect | <= 2 s | — | **PASS** (max 1.020 s) |
| Translation/cache per frame | p99 < 1 ms | — | **PASS** (0.431 ms uncached, 0.155 ms cached) |

## Official run #2 — post-ADR-0009 §6.6 rerun (19:37–19:38 MSK)

Purpose: re-measure B1 and B3 (plus helper/B2 regression) after the §6.6
amendment implemented immediate braille focus/caret plus a shared 2 ms
trailing braille coalescer, leaving speech holds unchanged. The official run
#1 JSONs above were not modified; all new files are in the timestamped
directory
`docs/reports/2026-12-21-perf-engineer-block040-b3-results/rerun-6.6-20261221T193728/`
(`daemon-perf-20261221T193811.json`, `helper-perf-20261221T193749.json`,
`functional-harness-14-checks-release-rerun-6.6.json`, `run_perf.log`,
`functional-harness.log`, `run-conditions.txt`).

Conditions: same shared-host/private-namespace harness as run #1; kernel
`7.3.4+deb13-amd64`, 16 CPUs, powersave governor, quiet-host script absent;
loadavg at start/helper `4.41 / 3.30 / 2.53` and daemon report `4.87 / 3.45 /
2.60` (higher than run #1's 2.1–3.2; builds had just finished), memory
pressure some avg10 0.00 avg60 0.04 avg300 0.01, full 0.00. Fresh release
binaries: `target/release/gorca` sha256
`a2bc9a128a308f86c05220e8fe194bc6bf9510d5af1556185ec99edb226303ae`,
`target/release/gorca-braille-helper` sha256
`a2a65b41a807557933e39aaa14dfb68bf1e70374a539fc9203ab8c609d19ed16`.
Same counts: helper 200; daemon focus 200, caret 200, route 200, B3 120
baseline samples (146 during-event samples; 267 keys sent vs 268 in run #1
because of reconnect timing), one of each reconnect event.

B1 before/after (daemon stimulus -> matching vr dots, ms):

| Measure | Run #1 p50 / p99 / max | Run #2 §6.6 p50 / p99 / max | Target 5 ms p99 |
|---|---|---|---|
| Focus | 5.90 / **6.49** / 7.20 | 2.51 / **3.61** / 3.66 | **PASS** (-2.88 ms p99) |
| Caret | 6.79 / **7.28** / 7.43 | 2.59 / **3.69** / 3.71 | **PASS** (-3.59 ms p99) |

Run #2 p95: focus 3.48 ms, caret 3.59 ms; zero missing frames and zero cell
mismatches on both loops (200/200 each). Both are under the 5 ms target and
15 ms ceiling. Helper boundary run #2: focus `Show` -> `Shown` p50 0.053 /
p99 0.154 ms, `Show` -> vr dots p50 1.061 / p99 1.125 ms; caret `Show` ->
`Shown` p50 0.055 / p99 0.105 ms, `Show` -> vr dots p50 1.053 / p99 1.114
ms; translation uncached p50 0.136 / p99 0.193 ms, cached p50 0.015 / p99
0.051 ms — all still PASS and not the bottleneck.

B2 (unchanged path, regression check; ms):

| Measure | Run #1 p50 / p99 / max | Run #2 p50 / p99 / max |
|---|---|---|
| Gorca-side `Route` -> daemon `Show` write | 0.281 / 0.592 / 0.657 | 0.137 / **0.279** / 0.526 |
| Route injection -> vr dots | 36.553 / 37.719 / 37.849 | 37.696 / 38.443 / 38.453 |
| Route injection -> app `SetCaretOffset` invoked | 35.959 / 37.176 / 37.360 | 36.925 / 37.736 / 37.783 |
| App SetCaret IPC after helper `Route` | 0.532 / 0.925 / 0.958 | 0.343 / **0.673** / 0.793 |

All 200 routed cells matched expected caret offsets; 0 missing re-braille
frames. B2 gorca-side PASS (p99 0.279 ms; injection -> dots remains brltty
virtual `vr` delivery-bound).

B3 (L1 keypress -> SSIP SPEAK around reconnect; ms):

| Measure | Run #1 p50 / p99 / max | Run #2 p50 / p99 / max |
|---|---|---|
| L1 baseline | 0.643 / 1.305 / 1.431 | 0.313 / **0.633** / 0.654 |
| L1 during reconnect events | 0.546 / 1.201 / 1.334 | 0.388 / **0.754** / 0.784 |
| Δp99 (event − baseline) | -0.104 | **+0.122** |

B3 PASS: Δp99 +0.122 ms <= 0.5 ms. Reconnect: unplug/replug 0.415 s, brltty
restart 1.025 s, helper kill 0.124 s — all <= 2 s. 267/267 keys produced
matching one-character SPEAKs; 0 missing, 0 order mismatch, 0 extra/stale
speech, 0 lost speech, 0 daemon restarts.

Functional harness re-verification on the new release helper: **14/14 PASS,
0 FAIL, 0 SKIP** (5 selftests + 9 scenarios; release helper path recorded in
the JSON; includes reconnect, resize, malformed input). Raw output in
`functional-harness.log` and JSON in the same timestamped directory.

Gate summary — official run #2 (§6.6, interim before review fixes):

| Gate | Target | Ceiling | Result |
|---|---|---|---|
| B1 focus | p99 <= 5 ms | 15 ms | **PASS** (p99 3.61 ms) |
| B1 caret | p99 <= 5 ms | 15 ms | **PASS** (p99 3.69 ms) |
| B2 route -> re-braille (gorca side) | p99 <= 5 ms | 15 ms | **PASS** (p99 0.28 ms; app IPC p99 0.67 ms) |
| B3 L1 Δp99 | <= 0.5 ms | — | **PASS** (+0.12 ms) |
| B3 reconnect | <= 2 s | — | **PASS** (max 1.025 s) |
| Translation/cache per frame | p99 < 1 ms | — | **PASS** (0.193 ms uncached, 0.051 ms cached) |
| Functional harness | 14/14 | — | **PASS** |

## Final after-review fixes official run #3 (19:57–19:58 MSK)

Purpose: final official verification on the final tree after the reviewer's
two must-fix §6.6 findings (stale-epoch `Show`s; pending braille slot cleared
by an unrelated `Show`) and cheap should-fixes. All previous result files
(run #1, run #2, decomposition) were kept untouched; new evidence is in
`docs/reports/2026-12-21-perf-engineer-block040-b3-results/final-review-6.6-20261221T195707/`
(`daemon-perf-20261221T195750.json`, `helper-perf-20261221T195727.json`,
`functional-harness-14-checks-release-final-review-6.6.json`, `run_perf.log`,
`functional-harness.log`, `run-conditions.txt`).

Conditions: same shared-host/private-namespace harness and counts (helper
200; daemon focus/caret/route 200; B3 120 baseline, 147 during-event samples);
kernel `7.3.4+deb13-amd64`, 16 CPUs, powersave governor, quiet-host script
absent. Loadavg: start/helper `3.84 / 3.73 / 3.97`, daemon report `3.10 /
3.57 / 3.91`; memory pressure some avg10 0.00 avg60 0.07 avg300 0.19, full
0.00. Fresh release binary `target/release/gorca` sha256
`bd58af41b44b80cd8dd97dc4016ec6d5234b20e4b00f83f00e40514ee4a7db39`;
helper release binary rebuilt/unchanged sha256
`a2a65b41a807557933e39aaa14dfb68bf1e70374a539fc9203ab8c609d19ed16`
(fresh `cargo build --release` runs for both; helper was already up to date).

| Measure | Run #1 pre-§6.6 | Run #2 §6.6 interim | Final after-review fixes |
|---|---|---|---|
| B1 focus p50 / p99 / max (ms) | 5.90 / 6.49 / 7.20 | 2.51 / 3.61 / 3.66 | **2.70 / 3.83 / 3.95** |
| B1 caret p50 / p99 / max (ms) | 6.79 / 7.28 / 7.43 | 2.59 / 3.69 / 3.71 | **2.86 / 4.08 / 4.13** |
| B2 gorca Route -> Show p99 (ms) | 0.592 | 0.279 | **0.733** |
| B2 route injection -> dots p99 (ms) | 37.719 | 38.443 | **38.576** |
| B2 app SetCaret IPC after Route p99 (ms) | 0.925 | 0.673 | **1.031** |
| B3 L1 baseline p99 (ms) | 1.305 | 0.633 | **1.306** |
| B3 L1 during-event p99 (ms) | 1.201 | 0.754 | **1.026** |
| B3 L1 Δp99 (ms) | -0.104 | +0.122 | **-0.280** |
| B3 reconnect unplug / brltty / helper (s) | 0.421 / 1.020 / 0.127 | 0.415 / 1.025 / 0.124 | **0.399 / 1.025 / 0.124** |

B1 final: focus p99 3.83 ms, p95 3.69 ms; caret p99 4.08 ms, p95 3.73 ms —
both **PASS** <= 5 ms target and 15 ms ceiling; 0 missing frames, 0 cell
mismatches (200/200 each). B2 gorca-side **PASS** (p99 0.733 ms <= 5 ms;
0 caret/frame mismatches). B3 **PASS**: Δp99 -0.280 ms <= 0.5 ms; 268/268
keys exact, 0 missing/order-mismatch/extra-stale/lost speech, 0 daemon
restarts; all reconnects <= 2 s. Helper run #3 all PASS (focus/caret dots
p99 1.31 / 1.09 ms; translation uncached p99 0.92 ms, cached 0.05 ms).
Functional harness: **14/14 PASS, 0 FAIL, 0 SKIP** (5 selftests + 9
scenarios) with the final release helper.

Final gate summary (run #3, current): B1 focus **PASS**, B1 caret **PASS**,
B2 gorca-side **PASS**, B3 Δp99 **PASS**, B3 reconnect **PASS**,
translation/cache **PASS**, functional harness **14/14 PASS**.

## Earlier baseline/smoke captures (retained, not gate evidence)

- `functional-harness-14-checks-debug-20261221.json`: test-engineer's 14
  checks, 5 selftest + 9 scenarios, PASS before fixes (debug helper).
- `smoke-debug-helper-perf-20261221T183742.json`: 10-sample helper smoke;
  focus dots p50 1.21 ms, caret dots p50 1.18 ms, translation uncached p50
  0.78 ms, cached 0.28 ms.
- `smoke-debug-daemon-perf-*.json`: five short debug attempts while building
  the daemon harness (first two failed: proxy log type bug, text caret
  calibration at unchanged caret 0; kept unmodified; later smoke 5 samples:
  focus p50 6.6 ms, caret p50 6.6 ms, route gorca Show p50 0.38 ms, B3
  reconnect 0.42/1.02/0.13 s).

## Known harness gotchas

- brltty `vr` suppresses unchanged Braille lines, so caret calibration must
  move the cursor to a different cell each step; initial caret 0 unchanged
  produces a helper `Shown` but no new vr frame.
- fakeapp `focus` is a no-op when the node is already focused; the harness
  tracks the last focus.
- fakeapp `text` scenario starts without an Activate event; the harness sends
  `activate` with `focus: "name"` before caret/route tests.
- `run-isolated.sh` defaults to pointing rtkit at the host system bus;
  `daemon_perf.py` sets `GORCA_HARNESS_RTKIT=0` to avoid it.
- helper proxy writes one JSON line per frame with `CLOCK_MONOTONIC` ns;
  B3 uses its `Shown` ack to time reconnect redraws.

## Remaining open items

- B1 target (5 ms) was missed in official run #1 (pre-§6.6) and decomposed
  to intentional Reader holds (focus `STORM_HOLD` 4 ms; caret `HOLD` 5 ms)
  plus ~1.1–1.6 ms timer-wheel/wake overhead. ADR-0009 §6.6 decoupled
  braille visual output from those speech/key-correlation holds; official
  rerun #2 passed B1 focus p99 3.61 ms / caret p99 3.69 ms, and the final
  after-review run #3 passes B1 focus p99 3.83 ms / caret p99 4.08 ms (see
  sections above). Diagnostic raw evidence:
  `b1-decomposition-{focus,caret}-release-b1-decomp-20261221T1915*.json` and
  matching trace `.tsv` files (plus 8-sample smoke JSON/TSV files labelled
  `smoke`).
- B2 routing matrices in real Text Editor, Terminal and Firefox browse (only
  the fake `text` form plus helper routing were measured).
- Additional §14.5 measurements not run: zero-display Reader overhead (L1
  Δp99 with braille enabled/no display and disabled; helper absence when
  disabled), hot-reload latency per key, secret canary sweep.
- Real-display checklist remains the M20 hardware gate (no braille hardware).
