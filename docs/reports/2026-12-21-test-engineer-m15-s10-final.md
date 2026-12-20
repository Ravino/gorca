# M15 S-10 final acceptance rerun (X-5/X-6 present, MF-R2-2, key-release fix, e2e typing)

Date: 2026-12-19 (report path per brief: 2026-12-21). Agent: test-engineer.
Commit snapshot: `962d411abeae5c94fc257440e30ccd5640155a1b` (clean `git archive HEAD` + test overlay;
working tree for `crates/` and `tests/chooser/` was clean except the uncommitted harness edits
listed below; no product files were edited by test-engineer).
Official attempt: `docs/reports/2026-12-21-test-engineer-m15-s10-final-results/attempt-20261219-230416-3573697`
(`matrix.md` in that directory). Earlier attempts in the same results directory are preserved and
described below.

## TL;DR

All S-10 rows pass on `962d411a` in private sessions:
- M8-EL Firefox 153.8.0esr and Chromium 156.0.8078.108: **7/7 steps, 0 FAIL, 0 XPASS, 3/3 repeats each** (`EL.open` P0 PASS, `EL.find.go` P1 PASS at 1.4 ms, `EL.h` PASS); 0 agreement warnings.
- M8-RD both browsers: **26/26 steps, 3/3 repeats each**; `RD.copy.say` PASS 2.2 ms; key p99 0.807 ms (Firefox) / 1.019 ms (Chromium).
- Core/release gates: W4 p99 43.2 µs (10k elements), W5 warm p99 1.016 ms next / 1.011 ms prev (100k), CH5 core 10k p99 25 µs (release) / 1.054 ms (debug), 4 MiB p99 5.49 ms (release) / 61.3 ms (debug); SM-3 200/200, SM-5 p99 52 µs, SM-7 PASS.
- CH4 full canary sweep PASS including **X-5** (sensitive app denylist) and **X-6** (new behavioral modal-prompt gate), terminal X-11, find/copy/clipboard read/elements; 0 canary occurrences, 0 canary bytes in logs; **0 SKIP metric rows**.
- Private Shell helper (real v4 on test-rig GNOME Shell 48): W6 sink p99 24.8 ms (≤ 50 ms), CH5 helper 10k p99 2.6 ms / 4 MiB p99 64.7 ms, SM-3 sink 200/200, SM-6 100 copies with 0 indicator/prompt nodes, helper journal canary 0.
- One intermittent P0 failure was observed in an earlier attempt (`RD.sa.stop` on Firefox) and is preserved; it did not reproduce in 3 subsequent Firefox repeats or any Chromium repeat.

## Harness changes (tests only, uncommitted; all under `tests/chooser/`)

- `tests/chooser/s10_m15_gates.rs`:
  - `s10_ch4_x5_sensitive_app_denylist_redacts_speech_and_mirror`: the `SKIP` branch is removed; the test now asserts `security.sensitive_apps` exists in the config schema (X-5 is mandatory).
  - New `s10_ch4_x6_modal_prompt_subtree_is_secret_at_core_pipeline`: behavioral gate through the real Core → app actor → fusion → mirror → Reader path. A connector announces an app, pushes a snapshot tree (modal `Dialog` with `StateSet::MODAL`, heading, `PasswordEntry`, canary `StaticText`; outside text; non-modal dialog with a password and a visible sibling) via `port.push_snapshot`, and answers Fetch/Ancestry/ChildSnapshots/Siblings/Subtree/CacheDump. Asserts nodes 1..=4 are `is_sensitive()` with fused `SemFlags::SECRET`, nodes 5/6/8 are visible, the non-modal password node itself is secret, the focus utterance inside the modal subtree is marked secret in `PresentationSink`, no non-secret presentation carries the canary, and the non-modal sibling speaks normally. Prints `S10|CH4_X6|PASS|...`.
- `tests/chooser/s10_inside.sh`: exports `S6_REQUIRE_PRIVATE=1` so `chooser::s6::s6_private_session_isolation_holds_when_required` executes (it previously printed `S6|PRIVATE_SESSION|SKIP` under the S-10 runner; `S10_REQUIRE_PRIVATE` does not cover it).
- `tests/chooser/run_s10.sh`: fails the run if any `S10|...|SKIP|` or `S6|...|SKIP|` metric row appears in the attempt logs (`skip_metric_rows=` in `status.txt`); matches indented cargo test rows too; snapshot description updated for the X-5/X-6 gates.

## Exact command

```sh
cd <repo> && . ./env.sh
S10_RESULTS_ROOT=<repo>/docs/reports/2026-12-21-test-engineer-m15-s10-final-results \
S10_RD_REPEATS=3 tests/chooser/run_s10.sh
```

The runner archives `HEAD` to `/tmp/gorca-te-s10-src.*`, copies the e2e overlay
(`crates/gorca-bench/src/e2e/{m8_steps.rs,web.rs,apps.rs}`) and `tests/chooser/s10_*`, appends
`s10_find_ch4.rs` + `s10_m15_gates.rs` to `crates/gorca-core/src/browse/tests.rs`, uses a dedicated
`/tmp/gorca-te-s10-target.*` (`CARGO_BUILD_JOBS=6`, debug info off, incremental off), and removes
both on exit. Every browser run is executed by `tests/harness/run-isolated.sh` with a private
compositor (`tests/web/probes/private_a11y_env.sh`); the unit/W4/W5/CH5 suite runs inside one
`tools/private-session.sh --no-display --quiet` session (`GORCA_PRIVATE_SESSION=1`,
`GORCA_HARNESS_DIR=/tmp/gorca-h.kQX6oQ`, private session/a11y/system buses); the helper gates run in
`contrib/gnome-shell-extension/test-rig.sh` with its own private bus/display/HOME. No live session,
bus, grab or live-screen write was touched.

## Environment

- Host: Debian 13, kernel 7.3.4+deb13-amd64, 16 CPUs, Intel Core Ultra 9 285H, governors `powersave` x16.
- Load: start `4.48 5.92 5.96 2/2556`, end `5.69 6.15 6.41 10/2620`; memory pressure start
  `some avg10=0.00`, end `some avg10=0.00` (`avg60=0.05`). Peak load during browser runs `11.09`.
- Toolchain: `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `cargo 1.99.1 (5f94df478 2026-08-27)`.
- Browsers: Mozilla Firefox 153.8.0esr, Chromium 156.0.8078.108.
- Target/snapshot: `/tmp/gorca-te-s10-src.*` / `/tmp/gorca-te-s10-target.*`, both removed after run;
  leftover private-shell workdirs were cleaned after verifying their recorded PIDs were gone.

## Pass/fail matrix (official attempt `attempt-20261219-230416-3573697`)

### Browser e2e (release daemon, private headless sessions)

| Scenario | Browser | Repeats | Result | Numbers |
|---|---|---|---|---|
| M8-EL | Firefox 153.8.0esr | 3 | **PASS** 7/7 each; 0 FAIL, 0 XPASS, 0 GAP | `EL.open` 0.8 ms (P0), `EL.move` 0.8, `EL.activate` 0.9, `EL.find` 0.5, `EL.find.go` 1.4, `EL.find2` 0.3, `EL.h` 0.7; 0 agreement warnings |
| M8-EL | Chromium 156.0.8078.108 | 3 | **PASS** 7/7 each; 0 FAIL, 0 XPASS, 0 GAP | `EL.open` 0.7 ms, `EL.find.go` 1.4 ms, `EL.h` 0.6 ms; 0 agreement warnings |
| M8-RD | Firefox 153.8.0esr | 3 | **PASS** 26/26 each | `RD.copy.say` 2.2 ms; key p99 median 0.807 ms (0.620–0.880); `RD.sa.stop` 0.6 ms |
| M8-RD | Chromium 156.0.8078.108 | 3 | **PASS** 26/26 each | `RD.copy.say` 2.2 ms; key p99 median 1.019 ms (0.948–1.101); `RD.sa.stop` 0.5 ms |

Step timings are from the last repeat; every repeat reported `M8-EL.pass=7/7` and
`M8-RD.pass=26/26`, `fail=0`, `xfail=0`, `xpass=0`.

### Core / release gates (private session)

| Gate | Result | Exact numbers |
|---|---|---|
| W4 elements list open on 10k nodes (release) | PASS | p50 37.97 µs, p99 43.231 µs (target 15 ms, ceiling 50 ms); filtered page cached p50 19.545 µs p99 20.165 µs, dispatch p99 283 ns |
| W5 find on 100k nodes (release) | PASS | cold build 137.38 ms (reported, not gated); warm next p50 912.713 µs p99 1.01594 ms; prev p50 903.063 µs p99 1.011088 ms |
| CH5 `info.clipboard` core (debug test build) | PASS | 40 trials: 10k p50 119 µs p99 1054 µs; 4 MiB p50 57.800 ms p99 61.253 ms; over 4 MiB `TooLarge -> clipboard_read_failed`; no history/viewer/last_spoken, logs=0 |
| CH5 `info.clipboard` core (release) | PASS | 40 trials: 10k p50 7 µs p99 25 µs; 4 MiB p50 2.529 ms p99 5.494 ms |
| CH4 elements list chooser/filter | PASS | 0 canary in labels, category speech, filter speech, history, logs |
| CH4 copy projection + clipboard write | PASS | `copied_chars=61`; 0 canary/token/X-11 line in projection, `Set` text, speech, history, logs |
| CH4 clipboard read | PASS | 0 canary in history, viewer, repeat-last, `speech.copy_last`, tracing, `ClipText` Debug |
| CH4 find flow | PASS | `captured_events=52`; 0 canary in speech, index, history, find history, logs |
| CH4 find terminal X-11 / secret hold | PASS | 0 canary in terminal review index; X-11 block and fail-closed hold unsearchable |
| CH4 X-5 sensitive app (behavioral, mandatory) | PASS | `security.sensitive_apps` parsed; snapshot + fused entry `SECRET`; focus utterance marked secret; ordinary control visible |
| CH4 X-6 modal prompt (behavioral, new) | PASS | modal subtree nodes 1..=4 `SECRET` in mirror; outside/non-modal 5,6,8 visible; non-modal password 7 secret; focus utterance secret; non-modal sibling speaks normally |
| SM-3 model-B projection equality | PASS | 200/200 equal, Shift+End then Ctrl+C at 5 ms, model `Virtual`, selected chars 7..18 |
| SM-5 Ctrl+C -> "copied" gorca-side | PASS | 200 trials: p50 35 µs p99 52 µs (ceiling 15 ms); key p99 46 µs; done p99 7 µs |
| SM-7 grab predicate | PASS | `commands::compile::sm7_tests::sm7_virtual_copy_gate_predicate_over_presets_layouts_modes_and_models` |
| Find key-release regression | PASS | `s10_find_prompt_key_release_must_not_cancel_pending_find` (release does not cancel the pending cold find) |
| Private-session isolation | PASS | `GORCA_HARNESS_DIR=/tmp/gorca-h.kQX6oQ`; private session/a11y/system buses; `DISPLAY` unset |
| S-6 chooser/prompt suite | PASS | 27/27; CH1 provisional p99 807 µs, refined p99 35 µs, sync 10k p99 2.653 ms (ceiling 5 ms); CH2 echo p99 16 µs; K2 chooser open/close/abort p99 322/42/48 µs, prompt open/cancel/submit p99 9/8/44 µs; CH3 stall/idle delay 0 ms; S6 `PRIVATE_SESSION` PASS |

Additional filtered suites, all 0 failed: `browse::tests::s10_` 12/12; commands-clipboard 8/8;
copy-unit 19/19; elements-source 12/12 (2 ignored = W4 release-only tests, run separately);
elements-browse 4/4; browse-copy, browse-ctrl-c, browse-selection-model, browse-selmirror,
browse-shift-end, browse-find-secret 1/1 each; browse-find-1..6 3/2/1/1/1/1; find-unit-review 18/18
(1 ignored = W5 release-only test, run separately); S-6 27/27; SM-7 1/1.

### Private Shell helper gates (real ShellHelper v4, test-rig GNOME Shell 48)

| Gate | Result | Exact numbers |
|---|---|---|
| Helper roundtrip | PASS | `hello gorca я😀`, empty, canary text |
| W6 sink 10k-character write | PASS | 40 trials: p50 1.491 ms p99 24.785 ms max 24.785 ms (ceiling 50 ms) |
| CH5 helper reads | PASS | 10k: 40 trials p50 1.381 ms p99 2.613 ms; 4 MiB: 20 trials p50 58.397 ms p99 64.657 ms (read deadline 250 ms) |
| Over-4 MiB helper | PASS | clean `TooLarge`, clipboard intact, no content in error |
| SM-3 sink equality | PASS | 200/200 exact write/readback |
| SM-6 100 copies | PASS | 100 copies at 15 ms spacing, no indicator/prompt |
| SM-6 Shell AT-SPI watch | PASS | polls=18, baseline/max nodes=1383, added_showing=39 (panel/button/label of other apps), indicator_or_prompt=0, errors=0 |
| CH4 helper journal / output | PASS | `CANARY_IN_SHELL_LOG=0 PAYLOAD_IN_SHELL_LOG=0 CANARY_IN_TEST_OUTPUT=0` |

Outer canary scan over all attempt logs: `canary_log_files_with_hits=0`,
`canary_in_shell_journal=0`; `skip_metric_rows=0`.

## Preserved earlier attempts and flake

1. `attempt-20261219-224200-3503993` (22:42–22:52, before the S-6 env fix): all suites passed
   (browser/e2e, private shell, private session), but `s6-chooser-prompt.log` contained
   `S6|PRIVATE_SESSION|SKIP|S6_REQUIRE_PRIVATE not set`. Kept; the fix (`S6_REQUIRE_PRIVATE=1` in
   `s10_inside.sh` plus strict skip-row detection) was applied before the next run.
2. `attempt-20261219-225326-3542848` (22:53–23:04): **failure preserved**, exit 1.
   `browser_firefox_rd_rc=1`; M8-RD Firefox 25/26 passed, `RD.sa.stop` (P0) FAIL:
   heard `"Uniform victor whiskey xray yankee zulu."`, expected `"Kilo lima"` and not later
   paragraphs; step time 9.2 ms; `loadavg` during the measurement `7.27 6.47 6.03 19/2759`
   (governor `powersave`); `M8-RD.key_ms.p99=0.898`.
   All other suites in that attempt passed, including Chromium M8-RD 26/26.
3. `attempt-20261219-230416-3573697` (23:04–23:16, official): Firefox M8-RD **3/3 repeats** and
   Chromium M8-RD **3/3 repeats** passed 26/26; all suites passed with 0 SKIP rows.

Across all three attempts the same `RD.sa.stop` step failed once in 5 Firefox RD repeats
(1/5) and 0/5 Chromium RD repeats, so this looks like an intermittent say-all-stop / speech-queue
timing race under host load; it is kept as a P0 flake for the owner to investigate.

## Remaining gaps and open items

- **X-10 private/incognito browser windows**: not implemented (ADR-0002 O-5 has no source signal);
  nothing in S-10 tests exercises it.
- **Helper allow-list cap**: the live ShellHelper only grants `clipboard` after the owner adds
  `"clipboard"` to the live allow-list rule; tests use a private test-rig with
  `["capture","clipboard"]`, so live virtual copy/clipboard reads were not exercised.
- **M8-RD helper**: the browser M8-RD run uses `tests/chooser/s10_mock_helper.py` on the private
  run-isolated bus (owns `org.gnome.Shell` + `org.gorca.ShellHelper`), because the headless
  browser world has no real Shell helper; the real helper v4 is covered separately by the
  private-Shell rig. A combined real-Shell + browser run was not done.
- **Full e2e-m8 corpus not rerun**: only M8-EL and M8-RD were run per brief; other e2e-m8 rows and
  baseline xfails (`QN.o.2`, `QN.w.1`, `FM.tab.real`, `SP.back`) were not re-verified here.
- **SM-6 indicator watch**: uses the Shell AT-SPI Accessible tree walk (`Cache.GetItems` is
  `UnknownMethod` on the test-rig Shell), so it detects new showing nodes/roles, not pixels.
- **Timing margins**: W6 sink p99 24.8 ms vs 50 ms ceiling and 4 MiB helper p99 64.7 ms vs 250 ms
  deadline at `powersave` governor with shared-host load up to 11; S-6 CH1 sync 10k p99 2.653 ms
  is above the 2 ms target but below the 5 ms ceiling on the loaded host. No soak was run.
- M8-RD step times in the matrix are from the last repeat; repeat aggregates and all logs are in
  the attempt directory.
