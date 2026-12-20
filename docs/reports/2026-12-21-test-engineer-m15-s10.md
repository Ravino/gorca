# M15 S-10 acceptance — find e2e, CH4 canary sweep, W5 release latency, M15 gate rows

Run date: 2026-12-19 20:46–20:55 MSK, final clean attempt `attempt-20261219-204617-2927004`.
Scope: `docs/reports/2026-12-20-architect-m15-m21-plan.md` §S-10, using S-7's find implementation
(`docs/reports/2026-12-21-rust-engineer-m15-s7.md`) and ADR-0034 §5 gates.
Base commit: `5f8ceb2381464f15fc4f1c29bf30b5ecb2f0a35f` (clean `git archive HEAD` snapshot plus only
the S-10 overlay: updated `m8_steps.rs` and the S-10 CH4 test file appended to `browse/tests.rs`).
Uncommitted S-8/S-9 work present in the working tree during this run is **not** part of the
snapshot or these results.

## TL;DR

The S-10 owned work is implemented and passes cleanly in a private headless session:
- `EL.find` expected-fail is removed; **Firefox and Chromium M8-EL pass 3/3 repeats each**
  (`EL.find` P1 PASS, `EL.h` P1 PASS, 0 FAIL, 0 GAP, 0 XPASS, 0 agreement warnings).
- **CH4 find cross-sink canary sweep PASS (3/3 tests, 0 canary occurrences)** across speech,
  cached index, speech history, find history, chooser filter, tracing events and logs;
  X-11 terminal lines and fail-closed `secret_hold` are unsearchable.
- **W5 release PASS**: 100k nodes, warm find next p50 918 µs / p99 1.013 ms, prev p50 911 µs /
  p99 1.053 ms (target 2 ms, ceiling 5 ms). Cold build 136.5 ms (reported, not gated).
- Full `chooser::s6::` re-run: **27/27 PASS**, including CH1/CH2/CH3, checklists en/ru and the
  previously failing S-6 rows (background key build, CH3 delay 0 ms, RU plurals, resume
  revalidation, history self-record).
- M15 overall is **not yet done**: W4 is blocked on S-8, W6/CH5/SM-3..SM-7 are blocked on S-9,
  the X-5 sensitive-app denylist is not implemented at this commit, and the full e2e-m8 corpus
  was not rerun (known P0/P1 non-pass rows remain outside S-7/S-10 scope, below).

## Changes delivered (all uncommitted)

- `crates/gorca-bench/src/e2e/m8_steps.rs`: `EL.find` loses its `.xf(...)` mark and stays P1;
  `EL.find.esc` setup step cancels the prompt before `EL.h`. Remaining `.xf` rows in the file:
  `QN.o.2` (P1 browser `<object>` limitation), `QN.w.1` (P2 browser spelling text attribute),
  `RD.copy.say` (P1 clipboard read, S-9/future), `EL.open` (P0, S-8 `browse.elements_list` on
  this commit). `m8_baseline.rs` itself needed no change (only rig marks `FM.tab.real`, `SP.back`).
- `tests/chooser/s10_find_ch4.rs`: three S-10 tests appended to `browse/tests.rs` in the snapshot:
  `s10_ch4_find_flow_never_leaks_canary_through_speech_index_history_or_logs`,
  `s10_ch4_find_terminal_x11_lines_and_secret_hold_are_unsearchable`,
  `s10_private_session_isolation_holds_when_required`; constants `S10-CANARY-4f9c2d`,
  `ghp_S10CANARY4f9c2d`; tracing capture subscriber.
- `tests/chooser/run_s10.sh`: clean `git archive HEAD` snapshot runner, dedicated `/tmp` target,
  release build, Firefox + Chromium M8-EL runs (two private worlds), one private session for
  unit/flow/CH4/W5, per-attempt result directory, whole-attempt canary grep, `matrix.md`;
  exit 0 pass / 1 failure / 2 build / 3 setup. Remove temp target/snapshot on exit.
- `tests/chooser/s10_run_browser.sh`: adapted `tests/web/m8/run_m8.sh` using
  `tests/web/probes/private_a11y_env.sh` + `tests/harness/run-isolated.sh`; Chromium uses daemon
  wake path (`GORCA_M9_AT=isenabled`, `GORCA_HARNESS_SCREEN_READER=0`).
- `tests/chooser/s10_inside.sh`: private-session inner runner (debug core test build; CH4, find
  unit/review, browse find flows, `chooser::s6::`; release W5 build/run; debug artifacts removed
  before release build and release artifacts removed afterwards).
- `tests/chooser/summarize_s10.py`: builds `matrix.md` from attempt metadata, metric lines,
  W5 output, and e2e step tables.
- Results: `docs/reports/2026-12-21-test-engineer-m15-s10-results/` (attempts preserved below).

## Exact commands

Final clean acceptance run, from repo root after `. ./env.sh`:

```sh
tests/chooser/run_s10.sh
```

Inside it:
- Snapshot: `git archive HEAD | tar -x -C /tmp/gorca-te-s10-src.* --exclude='bench/*' --exclude='.claude/*'`,
  then copy `s10_run_browser.sh`, `s10_inside.sh`, `s10_find_ch4.rs`, `m8_steps.rs`, append
  `s10_find_ch4.rs` to `crates/gorca-core/src/browse/tests.rs`.
- Build: `cargo build --release -p gorca-bench --bins -p gorca-daemon --offline` with
  `CARGO_TARGET_DIR=/tmp/gorca-te-s10-target.*`, `CARGO_BUILD_JOBS=6`, `CARGO_INCREMENTAL=0`,
  `CARGO_PROFILE_{DEV,TEST,RELEASE}_DEBUG=0`.
- Browser e2e (per kind):
  `/tmp/.../tests/chooser/s10_run_browser.sh <firefox|chromium> s10-<kind> <attempt>/e2e-<kind>
  <target>/release --only M8-EL --quick --repeats 3`.
- Private session:
  `GORCA_PASSTHROUGH="CARGO_INCREMENTAL CARGO_PROFILE_DEV_DEBUG CARGO_PROFILE_TEST_DEBUG CARGO_PROFILE_RELEASE_DEBUG S10_REQUIRE_PRIVATE" tools/private-session.sh --no-display --quiet -- bash <snapshot>/tests/chooser/s10_inside.sh <attempt> <snapshot>`.
- Inside that session: `cargo test -p gorca-core --lib --no-run --offline`, then
  `cargo test -p gorca-core --lib --offline <filter> -- --test-threads=1 --nocapture` for
  `browse::tests::s10_`, `find::`, six `browse::tests::*find*` filters and `chooser::s6::`; then
  `cargo test --release -p gorca-core --lib --offline find::latency_tests -- --ignored --nocapture --test-threads=1`.
- Whole-attempt scan: `grep -rIl "S10-CANARY-4f9c2d\|ghp_S10CANARY4f9c2d" <attempt>` excluding
  `s10_find_ch4.rs` itself -> `canary_log_files_with_hits=0`.

## Environment and isolation

Source: `attempt-20261219-204617-2927004/meta.txt`, `private-env.txt`.

- Host: kernel `7.3.4+deb13-amd64`, 16 CPUs, 30 GB RAM, governor `powersave` (all CPUs).
- Load: start `6.57 6.81 5.77` -> end `7.02 8.75 7.54`; memory pressure `some avg10=4.59` ->
  `1.19`. Sequential e2e/Firefox ran at load ~8.2–9.5, Chromium ~8.1–9.2, W5 at `7.02 8.78 7.54`.
  Numbers are labelled with these loads and `powersave`; treat W5 as under non-quiet load but
  still below the 2 ms target.
- Toolchain: `rustc 1.99.1`, `cargo 1.99.1`; Firefox `153.8.0esr`; Chromium `156.0.8078.108`.
- Private session: `GORCA_PRIVATE_SESSION=1`, `GORCA_HARNESS_DIR=/tmp/gorca-h.Q9GTtA`,
  session/a11y/system buses under `/tmp/gorca-h.Q9GTtA/run/`, `TMPDIR` and `XDG_RUNTIME_DIR`
  under the same private dir. `DISPLAY` unset (asserted by `s10_private_session_isolation_holds_when_required`,
  `S10|PRIVATE_SESSION|PASS|harness=/tmp/gorca-h.Q9GTtA bus=unix:path=/tmp/gorca-h.Q9GTtA/run/bus`).
  Browser runs each spawned their own private compositor worlds (`/tmp/gorca-h.IW5foT`,
  `/tmp/gorca-h.j8La9O`-style; logs show `/tmp/gorca-wl-*`), no live bus/display touched.
- Disk/RAM: root disk 4.4 GB free at end; `/tmp` target and snapshot removed after run
  (`no s10 tmp dirs` verified); no background test processes left.

## Final results — pass/fail matrix

### 1. e2e M8-EL (Firefox and Chromium, private headless worlds, 3 repeats each)

Firefox (`e2e-firefox/20261219T175051Z-steps.md`, load before `9.45 8.91 6.94`, end
`8.22 8.70 6.94`):

| Step | P | Status | ms | Heard |
|---|---|---|---|---|
| EL.open | P0 | XFAIL | - | silent; `browse.elements_list is Planned(M7): not implemented on main` |
| EL.find | P1 | PASS | 0.5 | "find" |
| EL.h | P1 | PASS | 0.9 | "heading" |

Chromium (`e2e-chromium/20261219T175117Z-steps.md`, load before `8.05 8.66 6.93`, end
`9.17 8.84 7.02`):

| Step | P | Status | ms | Heard |
|---|---|---|---|---|
| EL.open | P0 | XFAIL | - | silent; same S-8 reason |
| EL.find | P1 | PASS | 0.3 | "find" |
| EL.h | P1 | PASS | 0.6 | "heading" |

Gates for both: `M8-EL.fail = 0` PASS (threshold `<= 0`, 3 repeats), `M8-EL.gap = 0`,
`M8-EL.p0_not_pass = 1` (EL.open XFAIL), `M8-EL.xfail = 1`, `M8-EL.xpass = 0`
(no stale expected-fail passed), reader agreement gate: 0 disagreement warnings, exit 0.

Note: the M8-EL step only checks that gorca+Ctrl+F opens the find prompt and that Escape
cancels it. Typing a query into the prompt is blocked by the harness limitation below, so browser
matching/submit is covered by the in-crate flow tests, not by e2e.

### 2. Find unit/review/flow and CH4 sweep (private session, debug test profile)

| Log | Tests | Result |
|---|---|---|
| `s10-find-ch4.log` | 3 | **3 passed, 0 failed** (0.18 s) |
| `find-unit-review.log` | 13 | **12 passed, 0 failed, 1 ignored** (W5 ignore; 8.07 s) |
| `browse-find-1..6.log` | 9 across six filters (3+2+1+1+1+1) | **9 passed, 0 failed** |

CH4 metric lines:
- `S10|CH4_FIND_FLOW|PASS|0 canary in speech, index, speech history, find history and logs; captured_events=52`
- `S10|CH4_FIND_X11_TERMINAL|PASS|0 canary in terminal review index; X-11 lines and secret hold unsearchable`
- `S10|PRIVATE_SESSION|PASS|harness=/tmp/gorca-h.Q9GTtA bus=unix:path=/tmp/gorca-h.Q9GTtA/run/bus`

CH4 coverage (find):
- **X-1 password field**: secret node value/child text (`SemFlags::SECRET`) masked in the cached
  document find index; a query matching only the secret field answers "no matches"; the canary
  never appears in the folded index.
- **X-11 terminal/doc lines**: password prompt plus following 3 lines, PEM-like blocks and token
  assignments/high-entropy strings dropped from document/review indexes; terminal `held_model`
  with `secret_hold=true` makes the whole terminal unsearchable (fail-closed). Ordinary text
  before the prompt and outside secret hold stays searchable.
- **Speech, history, chooser filter, logs**: a visible "needle" match speaks the visible line and
  not the canary; speech-history list and `find_history` carry no canary; chooser filter typed with
  the canary is silent; tracing subscriber captured 52 events with 0 containing either canary;
  whole-attempt log grep found 0 files.
- **Not covered / blocked**: X-5 sensitive-app denylist (`Password`/`Keepass`/`KeePassXC`/token
  apps) has no implementation/config key on this commit; copy projection is S-9 (absent); browser
  e2e cannot type a query (harness limitation). Chooser-side CH4 remains covered by `chooser::s6::`.

### 3. W5 find latency (release build, private session, 100k nodes, warm index)

`w5-release.log`:
```text
W5 100k nodes: folded 1194312 scalars (1194312 orig), cold build 136.474543ms
W5 warm find next: p50 918.358µs p99 1.012852ms; prev: p50 910.841µs p99 1.053364ms
test result: ok. 1 passed; 0 failed
```
Host load at run `7.02 8.78 7.54`, governor `powersave`. Test assertion: p99 < 2 ms target
(ceiling 5 ms); both directions pass with >45% headroom at p99. Cold build is reported only.
(Previous S-7 report numbers: next p99 1.028 ms / prev 1.012 ms; consistent.)

### 4. CH1/CH2/CH3/CH4 and checklists — `chooser::s6::` rerun

`cargo test -p gorca-core --lib --offline chooser::s6:: -- --test-threads=1 --nocapture`:
**27 passed, 0 failed, 0 ignored** (1.44 s; 1422 filtered out).

| Row | Status | Detail |
|---|---|---|
| CH1_provisional_10k | PASS | p50 615 µs, p99 740 µs, p99.9 1451 µs, 200 samples (ceiling 5 ms / target 2 ms) |
| CH1_refined_10k | PASS | p50 10 µs, p99 25 µs, p99.9 34 µs, 200 samples |
| CH1_sync_10k | PASS | p50 1381 µs, p99 2215 µs, 40 samples; ListSource uses background key build |
| CH2_prompt_echo | PASS | p50 11 µs, p99 16 µs, p99.9 138 µs, 1000 samples, bad_effects=0, zero IPC |
| CH3 stall/idle Chooser + Prompt | PASS | delay_ms=0 for all 4 rows (stall 1000 ms cutoff, idle 300000 ms cutoff; alert +100 ms) |
| CH3_MODAL_KEY_ISOLATION | PASS | no modal key reaches app; safe non-grab_all grab set |
| CH4_SECRET_CANARY | PASS | 0 canary in sensitive speech/chooser/echo/filter/logs; captured_events=0 |
| CH4_SPEECH_HISTORY_EXCLUSION | PASS | sensitive placeholder and typing echo absent from chooser; placeholder only in review |
| CHECKLIST_COMMAND_LIST_EN_RU | PASS | focus=125, browse=234, review=125; all ru helps localized |
| CHECKLIST_SPEECH_HISTORY_EN_RU | PASS | titles/status localized; newest last; en/ru |
| CHECKLIST_NOTIFICATIONS_EN_RU | PASS | absent/present localized; S-4 native content PENDING |
| ABORT_REASONS / STALE_AND_LATE_PAGES / STALE_PAGE_DROP_LATEST_APPLIED / ASYNC_PAGE_FAILURES / COALESCED_MOVES / INVALID_ITEM_AND_ACTIONS / RESERVED_CHORD_DIAG / PRESET_KEYMAP_MATRIX / BRAILLE_VIRTUAL_EQUALITY / K2 / REPORT_FLAGS / COLD_THRESHOLD_AND_GEN_CANCEL | PASS | all 27 tests pass, including K2 open/close/abort/echo budgets (p99 <= 339 µs) |
| ABORT_RESUME_REVALIDATION | PASS (was FAIL in S-6) | `mode_after_surface_gone=Focus expected=Focus` |
| HISTORY_SELF_RECORD | PASS (was FAIL in S-6) | second open `"speech history first words 1 of 2 history, 2 items"` |
| RU_MATCH_PLURALS | PASS (was FAIL in S-6) | 1/2/5 plural forms correct in ru catalog |

`S6|PRIVATE_SESSION|SKIP|S6_REQUIRE_PRIVATE not set` is expected because S-10 passes
`S10_REQUIRE_PRIVATE`; the S-10 private isolation test verified the private environment.

### 5. M15 exit gate status (ADR-0034 §5 / plan §5)

| Gate | S-10 status | Evidence / blocker |
|---|---|---|
| CH1 chooser 10k filter | **PASS** (rerun) | p99 740 µs provisional, 25 µs refined; under 2 ms target / 5 ms ceiling |
| CH2 prompt echo | **PASS** (rerun) | p99 16 µs; K2 budget |
| CH3 stall/idle | **PASS** (rerun) | delay 0 ms, <= 50 ms |
| CH4 canary sweep | **PARTIAL / find PASS** | find flow + X-11/terminal + chooser S-6 pass, 0 leaks; X-5 denylist and copy projection absent on this commit |
| CH5 `info.clipboard` | **BLOCKED (S-9)** | no clipboard command/server implementation at HEAD snapshot |
| W4 elements list | **BLOCKED (S-8)** | `browse.elements_list` is Planned(M7) in snapshot; EL.open P0 XFAIL |
| W5 find 100k warm | **PASS** | release p99 1.013 ms next, 1.053 ms prev (target 2 ms, ceiling 5 ms) |
| W6 virtual copy private Shell | **BLOCKED (S-9)** | copy/clipboard S-9 code absent from snapshot |
| SM-3..SM-7 model B + grab predicate | **BLOCKED (S-9)** | SM-3..SM-6 require model B / virtual copy / clipboard and Shell checks absent from the snapshot; SM-7 exhaustive grab-predicate acceptance was not run in S-10 |
| e2e-m8 P0/P1 0 GAP | **NOT MET globally** | M8-EL: 0 FAIL, 0 GAP, 1 XFAIL (EL.open P0, S-8). Known GAP rows on full corpus: `FG.b.1` (P0), `FM.invalid` (P1); XFAIL P1: `RD.copy.say`, `QN.o.2`; XFAIL P2: `QN.w.1`. Full corpus not rerun in S-10. |
| Firefox/Chromium private runs | **PASS** | both M8-EL 3 repeats, private worlds, 0 agreement warnings |
| chooser/prompt checklists en/ru | **PASS** (rerun) | command list, speech history, notifications checklists |
| no live session | **PASS** | all runs private `/tmp/gorca-h.*`; no live bus/display touched |
| no soak | **PASS** | no wall-clock soak; injected/idle clocks in tests |
| `/gate` | **NOT RUN (S-10)** | targeted snapshot build/tests only; workspace gate deferred to integration owner (concurrent S-8/S-9 work in tree) |

## Preserved attempts (never overwritten)

Results root: `docs/reports/2026-12-21-test-engineer-m15-s10-results/`.

1. `attempt-20261219-202858-2864112` — first run, **failed**:
   - E0753: `tests/chooser/s10_find_ch4.rs` began with `//!` inner doc comments appended mid-file
     (`crates/gorca-core/src/browse/tests.rs`), so `build-core-test` failed (`5 previous errors`);
     browser e2e still ran and failed because `EL.find` prompt left the reader in Prompt mode and
     typed keys `l`, `a`, `g`, `go` were swallowed (silent), plus `EL.h` failed.
   - Kept unchanged as the failing record.
2. `attempt-20261219-203634-2888318` — second run, **all suites green except CH4 filter bug**:
   - `s10-find-ch4.log`: `running 0 tests; 0 passed; ... 1449 filtered out` because the filter was
     `s10_find_ch4::` while the appended tests are named `browse::tests::s10_*`.
   - It still recorded the same Firefox/Chromium EL.find PASS numbers and W5 p99 ~1.05 ms; kept
     unchanged as the pre-fix record.
3. `attempt-20261219-204617-2927004` — final clean run after both fixes:
   - `status_build=0`, `status_browser=0`, `status_tests=0`, `status_session=0`,
     `browser_firefox_rc=0`, `browser_chromium_rc=0`, `private_session_rc=0`,
     `canary_log_files_with_hits=0`; `S-10: all suites passed`.

## Product bugs / follow-ups for owners

1. **e2e typing into Prompt/Chooser modal does not work (harness gap, not product behavior)** —
   `crates/gorca-bench/src/e2e/web.rs:829-834` `Web::press` calls `FakeMutter::key_ex`
   (`crates/gorca-bench/src/e2e/apps.rs:312-320`), which sends `unichar=0`; the prompt entry
   classifier in `crates/gorca-input-api/src/lane.rs:646-710` needs a printable `ev.unichar`, so
   every typed key in Prompt mode is swallowed. `key_full` is already used by edit/webtext/m3/m6
   tests. To cover actual browser find typing/submit in e2e, change the e2e key path (likely
   `Web::press` or a prompt-specific step) to send printable unichar; while unfixed, `M8-EL`
   remains open-prompt + Escape + `EL.h` only. Owner: e2e harness owner / rust-engineer with
   `crates/gorca-bench/src/e2e` ownership.
2. **S-8 `browse.elements_list` not in this HEAD snapshot** — on commit `5f8ceb23`,
   `crates/gorca-core/src/commands/table.rs:1855` has `available: Availability::Planned(M7)`;
   `EL.open` is P0 XFAIL. Working tree now contains new S-8 files (`elements.*`), not included in
   S-10 snapshot; re-run `EL.open` after S-8 commits and remove its `.xf` mark. Owner:
   web-a11y-engineer (S-8).
3. **S-9 clipboard/copy absent from snapshot** — `W6`, `CH5`, `SM-3..SM-7`, `RD.copy.say` are
   blocked. Working tree now has new S-9a files; S-9b/private Shell copy needs its own private
   session acceptance, including the `clipboard` helper allow-list when live (owner decision per
   plan §5). Owner: rust-engineer (S-9).
4. **X-5 sensitive-app denylist missing** — CH4's X-5 requirement (password-manager/token apps
   excluded from find/copy) has no config key or code on this commit; find CH4 sweep covers X-1
   secret nodes and X-11 lines, not X-5. Owner: rust-engineer/web-a11y-engineer per plan.
5. **Full e2e-m8 P0/P1 corpus not rebaselined** — `FG.b.1` (P0) and `FM.invalid` (P1) remain GAP
   in the recorded M8 baseline (existing documented M8 issues, unrelated to find); `QN.o.2` P1,
   `QN.w.1` P2 are documented browser limitations. Owner: web-a11y-engineer.

## Missing environment / blockers

- No missing binary: `firefox` (`153.8.0esr`) and `chromium` (`156.0.8078.108`) are installed
  and ran; no heavy package installed.
- No live-session access required; all tests ran in private sessions.
- Blockers are code slices not present at the snapshot commit (S-8, S-9, X-5) and the e2e key
  injection limitation above.

## Risks / open questions

- W5 was measured at loadavg ~7–9 under `powersave`, not on a quiet host; it still clears the
  2 ms target by ~45%, but a quiet-host official measurement should be taken for the final gate
  record.
- Browser find e2e verifies opening/cancel/return-to-browse only; matching/wrap/count/history are
  covered by in-crate flow tests, not by a real browser query.
- The worktree currently has concurrent S-8/S-9 untracked changes; S-10 results are valid only
  for the clean `5f8ceb23` snapshot plus S-10 overlay. Re-run `tests/chooser/run_s10.sh` after
  S-8/S-9 land to refresh `EL.open`, copy/CH5/SM rows, and the global P0/P1 GAP table.
