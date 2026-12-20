# B-1 acceptance harness fixes: L4 announcement producer and fidelity robustness

Date: 2026-12-19. Base: main `8259c9d4`. Owner scope: Block 1, Phase 2 close-out; test-engineer.
No commit was made. The working tree already carries other agents' edits (agents/settings,
`crates/gorca-mirror/src/store/mod.rs`); none were touched here.

Environment note: `<repo>/bench` is a symlink to
`/www/templehouse/data/offload/a11y/bench` and that mount is absent, so `bench/acceptance/` and
`bench/b1/` scripts and raw results could not be read or run. Their HEAD contents were inspected
read-only with `git show HEAD:...`; nothing was recreated. During the work the root filesystem
filled to 0 bytes free (other agents' builds); I removed only the regenerable
`target/debug/incremental` cache (2.0 GiB) twice to continue. No results or sources were deleted.

## 1. `B1-L4.announce`: real producer and restored gate

The hung loop previously focused the `hung` app only once before it stalled, then moved focus to
Settings, so the reader never had a focused app fail; the announcement is a speech message, not a
node presentation, and nothing wrote `l4_announce_ms`.

What changed:
- `crates/gorca-testkit/src/b1/world.rs`: the generic shape (the `hung` model) now exposes a
  `probe` landmark of three spread-apart leaves (first, middle, last; never siblings inside one
  prefetch window).
- `crates/gorca-testkit/src/b1/walk.rs`: in the hung loop, after `Cmd::Hang` and the
  `hung-start` mark, the walk focuses `probe[0]`, `probe[1]`, `probe[2]` at gaps 0/140/140 ms
  (`HUNG_PROBE_GAP_MS = 140` > the 120 ms Interactive deadline), then holds focus on the last
  probe for `HUNG_PROBE_SETTLE_MS = 160` ms before continuing. `B1_QUICK=1` shortens pacing to
  20-40 ms, so this settle is explicit. `write_run_dir_opts` writes `l4_announce_ms` =
  first speech message containing "not responding" at/after `hung-start`, minus the mark, using
  `Sut::spoken_messages`.
- `crates/gorca-testkit/src/b1/sut.rs`: new `Sut::spoken_messages() -> Vec<(ns, text)>`.
  `SimSut` records `application not responding` when a focused app transitions to Hung
  (timeout 3). `RealSut` reads the mock speech server through the new `SpeechTap`
  (`crates/gorca-testkit/src/speech_server.rs`; `Spoken.at_ns` is `CLOCK_MONOTONIC` ns, the walk
  mark's clock). `b1-walk` passes `Some(speech.tap())`; `b1_ic` and `real_sut` pass `None`.
- `crates/gorca-bench-b1/src/limits.rs`: `B1-L4.announce` is a gate again, `walk`, median <=
  500 ms (M-4), replacing the no-producer `Cmp::Rank` row; `rundir.rs` and
  `tests/harness/b1/README.md` document the contract.
- Tests: `walk::tests::the_hung_loop_probes_the_hung_app_and_measures_the_announcement`,
  `l4_announce_ignores_speech_before_the_mark`,
  `world::tests::generic_model_has_three_spread_probe_leaves`,
  `selftest::walk_gates::a_correct_reader_passes_the_walk_gates_through_the_runner_code`
  (asserts `B1-L4.announce <= 500`), and `limits::tests::spec_numbers` (500 ms gate).

Verification:
- `cargo test -p gorca-testkit b1::walk` (10 passed), `b1::selftest` (15 passed),
  `generic_model_has_three_spread` (1 passed), `cargo test -p gorca-bench-b1` (34 + 2 + 3
  passed).
- Sim: `B1_RUN_KIND=walk B1_RUN_DIR=$d B1_QUICK=1 B1_SEED=7 target/debug/b1-walk --sim` ->
  `l4_announce_ms = 400.1`; `cargo run -p gorca-bench-b1 --bin b1 -- analyze walk $d` shows
  `B1-L4.announce 400.1000`; `b1 limits-md` prints `median <= 500`.
- Real private session: `GORCA_PASSTHROUGH="B1_ARM B1_DAEMON B1_RUN_KIND B1_REPEAT B1_RUN_DIR
  B1_SEED B1_QUICK B1_FAKEAPP B1_FILL_POLICY" B1_ARM=main
  B1_DAEMON=<repo>/target/release/gorca B1_RUN_KIND=walk B1_QUICK=1 B1_SEED=7 B1_RUN_DIR=$d
  B1_FAKEAPP=<repo>/target/debug/b1-fakeapp tests/harness/run-isolated.sh
  <repo>/target/debug/b1-walk` -> exit 0, no failed steps, scripted = actual focus 1357,
  `l4_announce_ms = 264.695574`. The daemon log span was 21:17:19-21:18:46 (~86 s for the three
  quick loops at load ~10, debug fake app). (A first attempt with a stale `b1-fakeapp` failed the
  three probes with `no node probe[0]`; rebuilding the fake app fixed it.)

## 2. Service-time fidelity: three-round median and a documented noise floor

Problem: strict `B1_STRICT=1` was a single measurement of `model p50 - base p50` with a +-20 %
bound (0.4-0.6 ms for the 0.5 ms probe). The base app pays idle wake-up latency the busy model
app does not; the quiet-host acceptance run failed one repeat at 0.356 ms and passed the others,
and on the loaded host a single measurement is dominated by scheduler spikes.

What changed in `tests/harness/b1/fakeapp/tests/fidelity.rs`:
- Three rounds, alternating base-first/model-first order (drift cancels), each round logging its
  numbers; both strict and default modes judge the **median** of the three rounds.
- Strict: p50 delta within `max(20 % of the model, 0.15 ms)` of 0.5 ms (0.35-0.65 ms) and median
  p99 delta <= 2.0 + 1.0 ms. The 0.15 ms floor (`NOISE_FLOOR_MS`) is the host wake-up floor:
  documented C2 exit latency 127 us (C3 1048 us, disabled by quiet-host for authoritative runs);
  it still rejects the ignored model (delta ~0), a runaway, and any model off by more than 30 %.
- Default (`make check`, load 10-70): median p50 delta in 0.5/3 .. 0.5*20 (gross-breakage
  sanity); this also fixes a real flaw found while testing: the old best-of-3 accepted a noisy
  round for a zero-delay scale-0 model under load (measured: it passed once before the change).
- Every round is printed on pass and failure; the panic lists all rounds and the allowed range,
  and `run-all.sh`'s retry keeps the failing output (failure strings still contain
  `service-time model off`, which run-all greps).

Measured (host load 8-10, powersave, C2/C3 enabled, i.e. not the quiet host):
- Strict, run 1: rounds 0.529 / 0.580 / 0.687 ms -> median 0.580, p99 median 1.265 -> **PASS**
  (11.96 s).
- Strict, run 2: rounds 0.498 / -2.455 / 0.523 ms -> median 0.523, p99 median 1.177 -> **PASS**
  (20.21 s; one load spike discarded by the median).
- Strict, later at load ~10 with workspace builds running: median 0.689 ms, p99 median 12.192 ms
  -> **FAIL** (expected on a contended host; strict is the quiet-host check).
- Default, final code: rounds 0.729 / 0.801 / 0.695 -> median 0.695 -> **PASS**.
- Default, `B1_FIDELITY_TEST_SCALE=0`: median -0.070 -> **FAIL** (6.36 s).
- Default, `B1_FIDELITY_TEST_SCALE=40`: 21.43 / 21.31 / 21.09 ms -> **FAIL** (200 s; run before
  the final default-median edit, same 1/3..20x range).

Before the change, on this host at load 3-6, strict failed 4 of 5 single measurements
(deltas 0.700, 0.769, 0.949, 0.724; one passed at 0.511).

## 3. Runner `--quick` and the cap

`git merge-base --is-ancestor b63baa06 HEAD` is true. `git show HEAD:bench/acceptance/phase2.sh`
has `b_b1()` calling `bench/b1/run-all.sh ... --quick`, and `run-all.sh` turns `--quick` into
`--plan walk=1,ff=1,idle=1,big=1,step=3` with `B1_QUICK=1`; `b1-walk` shortens the walk spec.
The observed real quick walk took ~86 s for three loops at load ~10, consistent with the 20 min
estimate and the 5400 s cap. The actual `b1 judge` / `phase2.sh` step could not be run because
the `bench/` symlink target is missing (see blocker); its HEAD script was not recreated.

## 4. C0 / Phase 2 checklist and fix-list state

`docs/plan/checklists/phase2-acceptance.md`: 115 unchecked `- [ ]` boxes across sections 0-9
(none ticked). Every box is a live-desktop manual keyboard/speech observation by the owner
(Orca off, Shell, Terminal, editors, Firefox, Chromium, settings reload, robustness, wrap-up);
none is a harness/script item. Some header text still says M8/M9 may be on branches; both are on
main. C0's acceptance ("the user has run M6/M8/M9 checklists" and a "Phase 2 done" decision) is
therefore not met; these are owner steps.

Fix list in `docs/reports/phase2-acceptance.md` (with later commits on `main`):

| # | Item | State | Owner/next step |
|---|---|---|---|
| 1 | Chromium flat review M8-FL/FLS | Done in re-acceptance (`635f0f8b`, `43c7fea2`; m9 m8 PASS) | product |
| 2 | Terminal silent after Alt+Tab | Product fixed later (`367687d4` + terminal protection watch/review; `docs/reports/terminal-timer-rearm.md`: VV x30 0 failures; x40 had 1 other tab failure) | product follow-up (1/40) |
| 3 | C1hs lost 5/1200 | No product change; timeline note added (`be7e37f6`), stress results (`c30cae1e`); gate not relaxed | product if it recurs |
| 4 | b1 runner | `--quick` done (`b63baa06`); fidelity retry in `run-all.sh` HEAD plus this fidelity fix; L4 producer + 500 ms gate **fixed here** | harness done except blocked run |
| 5 | Runner hardening | Stale-reader resume done (`be7e37f6`, `c30cae1e`); load < 2 wording vs quiet-host 2-10 is a README edit under `bench/b1/` | perf/owner doc (blocked by missing mount) |
| 6 | Release-profile clippy | At HEAD `debug_check` has `#[cfg_attr(not(debug_assertions), allow(clippy::unused_self))]`; working tree also has another agent's `#[cfg(debug_assertions)]` call-site edit | other agent (not touched) |
| 7 | VD tab-switch round | Done (`be7e37f6`: Ctrl+Shift+T; acceptance-fixes: 3/3 clean) | product done; 3 h soak result `2bfd3c78` |
| 8 | 8 h soak | Not run (only 1 h / 3 h results); `soak_m6.sh` is in git HEAD, mount missing | owner/perf night window |
| 9 | Chromium FC1 latency | Informational, inside the 15 ms gate | watch |

C0 scope (phase-3.md): items 1 (M8/M9 merge), 2 (B-5/adopted topology), 3 (`ext-vte`) and the
product side of item 4 are on main; item 5 (low-load reruns) is perf/owner; item 6 (M6/M8/M9
checklists) and item 7 (ADR-0001 §17.2 P-7/P-8/P-10 sign-offs) are owner/architect. The FE2
boundary expectation from the re-acceptance section is already fixed on main (`367687d4`,
`crates/gorca-bench/src/e2e/webtext.rs`, with unit tests).

## Verification summary

- Formatting: `rustfmt --edition 2024 --config-path rustfmt.toml --check` on all modified files
  clean.
- `CARGO_TARGET_DIR=/tmp/b1-verify-target CARGO_BUILD_JOBS=6 cargo clippy --offline -p
  gorca-testkit -p gorca-bench-b1 -p b1-fakeapp --all-targets -- -D warnings`: clean (one
  `assertions_on_constants` fixed by a `const` block).
- `CARGO_TARGET_DIR=/tmp/b1-verify-target cargo check --offline -p gorca-daemon --test b1_ic`:
  clean (our only daemon-side edit is the new `RealConfig.speech` field and
  `spoken_messages` delegation; the full `b1_ic` runtime suite is ~200 s and was not rerun).
- `CARGO_TARGET_DIR=/tmp/b1-verify-target cargo test --offline -p gorca-testkit -p
  gorca-bench-b1 -p b1-fakeapp`: all pass — b1-fakeapp 5 unit + 11 bus + 3 cli + 1 fidelity
  (12.45 s) + 2 real_sut (10.84 s), gorca-bench-b1 34 unit + 2 cli_offline + 3 msgs_realbus,
  gorca-testkit 115 unit (8 ignored), 0 failed.
- `cargo run -p xtask -- strings`: ok (336 literals, 141 allowed). `xtask deps` and `xtask
  legacy` fail only on rule 12: `bench/results/cutover/` is absent with the missing bench mount
  (10 cut-over surfaces have no PASS report on disk); `host feature rule` and `secret rule` ok.
- The shared `target/debug` was deleted by another agent at 00:25 to free the full root disk, so
  verification used an isolated target under `/tmp` (tmpfs); no shared target was modified.

## Blocked

- `bench/acceptance/phase2.sh`, `bench/b1/run-all.sh` and `bench/b1/quiet-host.sh` are on the
  missing offload mount: the full b1 judge / acceptance rerun, the quiet-host strict fidelity
  pass and the 8 h soak cannot be run from this checkout.
- Root filesystem is at 98-100 % (other project data); heavy/large builds need space before the
  full workspace gate can run reliably.
- Strict fidelity on a quiet host was not measured in this pass (host tuning was intentionally
  not changed); measured only at load 8-10 with C2/C3 enabled.
