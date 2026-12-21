# Block 0.5.0 M19 AccessKit gate evidence (final tree, perf-engineer)

Date: 2026-12-22 (local; UTC run 2026-12-21 21:26–21:35). Status: **all M19 gates
M19-1..M19-12 pass** on the final tree after M-1..M-4 fixes; previous
test-engineer result directories untouched. No production code changed.

## Artifacts

- New gates run directory (never overwrites prior runs):
  `docs/reports/2026-12-21-test-engineer-block050-results/gates-20261221T212646Z-Doj80a/`
  - `gates-result.json` — final merged result (overall `PASS`, M19-10 `pass`).
  - `gates-result.runner-original.json` — untouched `run_gates.sh` output
    (`PARTIAL`, with M19-10 pre-perf `partial`).
  - `m19-10-focus-ab-20261222T003525.json` and `m19_10_focus_ab.log` — raw
    M19-10 interleaved A/B samples, per-run process checks and conditions.
  - `gates-*` step logs (`xtask_tests.log`, `n2_driver.log`, `connector_api.log`,
    `connector_accesskit.log`, `acceptance.log`, `m19_4.log`..`m19_7.log`,
    `fuzz/`, `config_tests.log`, `sem_accesskit.log`) and `n2/evidence/`.
- New harness script (measurement only, no production changes):
  `tests/harness/accesskit/m19_10_focus_ab.py`.
- Prior results directory
  `docs/reports/2026-12-21-test-engineer-block050-results/gates-20261221T212153Z-jx7b4E/`
  remains untouched.

## Conditions

- Same shared host / private-session harness: kernel `7.3.4+deb13-amd64`,
  16 CPUs, governor `powersave` (cpu0/cpu8), `bench/b1/quiet-host.sh` absent in
  this checkout; live desktop running. `run_gates.sh` release tests: gate
  runner recorded loadavg `0.77 / 2.68 / 3.43` at start (no other cargo builds
  running; `git_head d756178d…`, dirty tree 200 files as expected for the
  slice).
- M19-10 ran after rebuilding the release `gorca` binary from the current tree
  (the stale `target/release/gorca` from the 0.4.2 build was schema 8 and was
  rejected by schema 9 config): `target/release/gorca` sha256
  `9f59bfa96b6b46014bfb2603c6b999a006ea6dcd0f89dbb40874f2e67185269d`.
  M19-10 interleaved arm loadavg 1m ranged 2.45–3.47, 5m 2.71–2.94, 15m
  3.17–3.27; memory pressure some avg10 0.00; all runs release.

## M19 gate results (final merged `gates-result.json`)

| Gate | Status | Measured evidence |
|---|---|---|
| M19-1 Core dependency isolation | **pass** | `cargo xtask deps` tests pass (incl. core-path and AccessKit confinement); `Cargo.lock` accesskit packages: none; rule 14/1/3 covered. |
| M19-2 N2 dual exposure | **pass** | 4 prefer/order combos (atspi/accesskit × both orders): 1 app actor, 20 moves, 20 utterances, 0 duplicates; preferred owner Atspi/AccessKit as configured; N2 private-session tests pass. |
| M19-3 Arbitration table | **pass** | `gorca-connector-api` 21 tests, `gorca-connector-accesskit` 34 tests, acceptance arbitration tests pass; preemption/retry/zero leaked owners covered. |
| M19-4 C-1/C-2 | **pass** | `push` p99 0.155 µs (<1); C-2 p99 0.0146 ms, max 0.0457 ms, all replies ≤ deadline+5 ms; local query p99 0.0146 ms (release limit ≤0.2). |
| M19-5 Update apply | **pass** | 10k tree, 200 changed nodes: incremental total p99 0.150 ms, apply p99 0.071 ms (≤2); full 20k tree total max 31.375 ms, apply max 21.225 ms (≤100). |
| M19-6 Memory | **pass** | 10k tree + snapshot cache RSS delta 23.0 MiB (≤32); 60.00 s churn growth 0.25 MiB (≤8), 25,462 iterations; live nodes 10,000. |
| M19-7 Event storm | **pass** | 60.00 s at 9,999.95 updates/s (600,000 producer updates); focus lost 0, other-app errors 0, other-app p99 delta −0.026 ms; ingress pushed 172,984 / coalesced 142,758 / announcements dropped 0; invalid 0, protocol errors 0, session panics 0. |
| M19-8 Malformed/bounds | **pass** | 10 s fuzz: 26,932,672 frames, 1,000 invalid trees (1,000 rejected, 0 accepted), 0 panics, 0 crashes; 100 guard sequences closed after 3 invalid, other sessions unaffected. |
| M19-9 Privacy canaries | **pass** | In-process canary test PASS, N2 canary sweep + web refusal PASS (0 canary bytes in logs/presentation/explain; gecko AccessKit app refused with 0 app actors); evidence `n2/evidence/present-privacy-*.jsonl`. |
| M19-10 Zero overhead disabled | **pass** | M19-10 focus A/B: disabled p50 0.6726 / p95 1.1149 / p99 1.3364 / max 2.8135 ms; enabled p50 0.7348 / p95 1.1738 / p99 1.3757 / max 2.1451 ms; **Δp99 (enabled − disabled) +0.0393 ms** (abs 0.0393 ≤ 0.1 target). Process check PASS: disabled arm has no configured/default socket, no Unix listener inode/fd, no AccessKit thread; enabled arm has live 0600 socket + listener fd; OS thread inventory identical (23 threads: gorca, gorca-drain-0, gorca-reader, gorca-reaper, gorca-watchdog, 18×gorca-worker). N2 disabled no-socket/AT-SPI baseline and safe-mode no-listener tests PASS. |
| M19-11 Config schema 9 | **pass** | `gorca-config` release tests: 213 passed, 0 failed; schema 8→9 migration preserves comments/unknown keys/defaults; invalid path/enum diagnostics; restart rows covered. |
| M19-12 Mapping + text identity | **pass** | `gorca-sem-accesskit` release tests: 49 passed, 0 failed; 100% role/state/property accounting or unmapped list; golden `SrcRecord`s; N-3 text-run churn 0 spurious CaretMoved/FocusChanged, stable container key. |

## M19-10 measurement detail (ADR-0014 §12)

- Method: fresh private AT-SPI session per arm (`run-isolated.sh --hold`), release
  `gorca`, fake AT-SPI `form` app, mock SSIP server. Metric = fakeapp
  `focused=1` signal emit (`CLOCK_MONOTONIC ns` from fakeapp reply) → first
  matching SSIP `SPEAK` body receipt (`CLOCK_MONOTONIC` in mock server).
  Arms interleaved in 4 rounds of 200 samples per arm, order rotated
  (`disabled,enabled` / `enabled,disabled`); 35 ms quiet after each SPEAK
  (> `RAPID_FOCUS` 20 ms). 800 samples/arm, 0 missing, 0 stray SPEAKs.
- Per-round medians show expected shared-host drift (disabled 0.41–0.83 ms,
  enabled 0.41–0.87 ms), so aggregate p99 and the interleaved design are the
  gate numbers. ADR M19-10 defines only the Δp99 target ≤ 0.1 ms (no separate
  absolute ceiling); absolute p99 ~1.3–1.4 ms is far below the 5 ms/15 ms
  product latency bounds.
- Process check: AccessKit connector is a supervised Tokio task on the existing
  runtime (not a dedicated OS thread even when enabled); disabled adds no
  socket/Unix listener fd and no AccessKit thread and has the identical OS
  thread inventory as enabled.

## Not measured / remaining notes

- **Telegram live owner-side**: `manual_checks.telegram_live` remains
  `not_verified_owner_side` in `gates-result.json` (requires an authenticated
  live Telegram Web A session in a disposable Firefox profile; inline replay
  cannot prove AT-SPI geometry/action/pointer behavior).
- No production code or harness bugs found; no code changes made. The only
  harness addition is `tests/harness/accesskit/m19_10_focus_ab.py`; `gate_runner.py`
  intentionally leaves M19-10 partial for this separate perf run.
- Newton live transport remains out of scope (R5, ADR-0014 §15).
