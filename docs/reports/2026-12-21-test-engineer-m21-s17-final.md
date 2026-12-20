# M21 S-17 final acceptance — clean commit 8a3303cd

Date: 2026-12-21 (runs 2026-12-20 UTC). Agent: test-engineer. No commit; no live session, live
bus, live display or live helper touched. All runtime checks used `tools/private-session.sh`
(`tests/shell/run_shell.sh`, `tests/parity/helper_world.sh`); every run exited 0 and the private
runner's live-bus leak check passed.

Commit: `8a3303cda455b6e8c2e5070c38df49e05bf8e20a` (`fix: close M21 acceptance defects; move
parity harness under tests; seal graph stable-path privacy`). Code at the code-tree level matched
this commit when the work started (only `.claude/` config files and an untracked `gorca.err`
differed). Acceptance ran from a `git archive HEAD` snapshot `/tmp/gorca-s17f-src` (90 MB) and,
for git-history-dependent xtask rules, a clean shared clone `/tmp/gorca-s17f-git` detached at the
same commit. The working tree changed concurrently under other agents after the snapshot was
taken; nothing of theirs was used for runtime acceptance. While this run was in progress another
agent committed R9 fixes as `73109d73` (HEAD moved; that commit also captured some intermediate
result files from this directory); this agent made no commit and changed only
`tests/parity/r4_run.py` post-matrix for coordinator R9-S3 (see the last section).

Build (dedicated `CARGO_TARGET_DIR=/tmp/gorca-s17f-target`, `CARGO_PROFILE_RELEASE_DEBUG=0`,
`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_INCREMENTAL=0`,
`CARGO_BUILD_JOBS=8/10`):

- `cargo build --release -p gorca-daemon --bin gorca`: 3m18.830s, 45,507,536 B binary
  (`logs/build-release.log`).
- `cargo run -p xtask -- build-ext`: 26.098s, installed `ext-gnome-shell` and `ext-vte`
  `gorca:ext@0.5.0` under `/tmp/gorca-s17f-target/release/extensions/` and `debug/extensions/`
  (`logs/build-ext.log`). VTE and Shell R4 daemon logs have no extension warning. The helper-world
  rig copies the binary to `WORK/rs-a`, so that copy has no adjacent extensions and logs the
  installed `/usr/local/lib/gorca/extensions` `@0.4.0` refusal; the helper path does not depend on
  those WASM policies (helper 17/17 passed).

All results are preserved under
`docs/reports/2026-12-21-test-engineer-m21-s17-final-results/` (logs, R4 JSON/MD and app/daemon
logs, helper JSON/logs, graph JSONL/logs, R9-S3 reruns). Host governor was `powersave` for every
measurement; load/governor are recorded in each R4/helper JSON and in the G1 log. Available RAM
stayed 11-14 GB; `/tmp` target was kept small and removed at the end.

## Acceptance matrix

| Gate | Result | Evidence and numbers |
|---|---|---|
| R1 review step ≤3 ms p99 | PASS | Release `review::tests::r1_a_step_on_a_big_valid_model_is_fast_and_pure`: p50 1.693 µs, p99 2.143 µs, worst 7.921 µs over 2000 steps (zero-IPC asserted). `logs/r1-release.log`. A measurement-only `eprintln!` was added in the disposable snapshot copy, not in the repo. |
| R2 Document / Text first line (15 ms / 5 ms p99) | PASS | Document p50 135.099 µs, p99 199.725 µs; Text p50 287 ns, p99 373 ns. `logs/r2-document-release.log`, `logs/r2-text-release.log`. |
| R3 click → pointer/action delivered (50 ms wall / 20 ms) | PASS | Real helper + private Shell: `mouse.left_click` delivered app CLICK in **6.03 ms** wall (R9-S3 rerun 5.80 ms; budget 50 ms; wall includes gorca-side work). `route_to_review` spoke `Mouse moved`; `say_position` `window, 266, 234`; `review_to_pointer` `Activate me, label`; `review.activate` delivered the AT-SPI action (295.01 ms measured from before the Insert-held chord, which includes the harness's ~160 ms chord sleeps/D-Bus calls; not the `mouse.left_click` R3 row). `helper-e2e/helper_e2e.json`. |
| R4 parity matrix, 8 surfaces | PASS on GTK3/GTK4/browsers; pre-existing Shell/VTE gaps; Qt5 blocked, Electron absent | GTK3 **64/64**, GTK4 **64/64**, Firefox **44/44**, Chromium **44/44**, Shell **20/22**, VTE **18/21**, Qt5 **16/22 with all 22 rows meaningless/6 exceptions** (daemon says `no focus` throughout), Electron not installed. BUG-A/B/C/D, helper BUG-E/F and GAP-1 fixed; no new parity failures. Details below. |
| G1 snapshot build (≤5 / ≤50 ms) | PASS | Release `cargo bench -p gorca-graph --bench graph_snapshot`, load 2.04→2.11, `powersave`, 14 GB free: 10k `best=2.296 median=2.404 p99=3.115 ms`; 100k `best=21.948 median=22.465 p99=23.511 ms`. `logs/g1-bench.log`. Bench is the synthetic balanced tree (R8-S7 scope note). |
| G2 StablePath recall ≥95% | PASS | SPA reload fixture test: 385/398 surviving logical paths unchanged = **96.7%** (assertion ≥95 passed); restart-with-persistent-key equality test in `gorca-graph`; doc 39 + graph 24 + mirror 81 tests passed. `logs/graph-crates-release.log`. Live export source remains the S-16 fixture seam (open design). |
| G3 JSONL canary, raw text, determinism | PASS | Two CLI exports of `graph-doc-canary.json` with the same state dir: both **2601 B**, byte-equal, sha256 `ee8ad235…26a7`; `desktop-x5.jsonl` 1140 B with all 3 nodes `redacted:true`; 0 canary/raw-text hits (`S17-PASSWORD/TEXT/X11/TERM/DESKTOP`, app name, visible labels, `Password:`); outputs and `graph-key` mode 600 (key 33 B, kept in `/tmp`, not committed). `graph/*.jsonl`, `graph/sweep.log`. |
| G4 where / caret_where ≤1 ms | PASS | 2000 samples each: `review.where` p99 0.0007 ms (max 0.0029), `info.caret_where` p99 0.0033 ms (max 0.0070). `logs/ch4-g4-overlay.log`. |
| JumpTo / graph / marks / desktop / pointer | PASS | `review::jump` 3; full `review::` release 226 passed (224 existing + 2 CH4/G4 overlay), 3 ignored; core integration `pipeline` 7, `pointer` 9, `secret_x5_x6` 10; `gorca-daemon --lib graph_export` 9; `gorca-output-api` 31 + `cue_admission` 2; `gorca-connector-api` 11; `gorca-config presets` 4 (NVDA above/below binding); `gorca-shell-helper` 38 + `fake_helper` 25; `gorca-connector-atspi` 224 + `harness_focus` 4 + `path_table_rss` 1; `gorca-doc` 39, `gorca-graph` 24, `gorca-mirror` 81. |
| CH4 secret sweep incl. X-5/X-6 | PASS | Overlay: 0 canary bytes in speech, say-all chunks, clipboard, AtOffset fetches and Review Debug for Object/Screen/Text/Terminal/X-11/X-5/X-6; all-secret Screen model fails closed (zero chunks), non-secret control speaks all lines, mixed Screen copy copies `Cancel` with secret zones dropped, late canary dropped after force-secret mark, find never echoes canary. Helper world secret fixture: clipboard 40 B `Parity Secret Close button\nVisible alpha`, canary absent from speech/clipboard/logs (scan hits `[]`). Core `secret_x5_x6` 10 tests pass; X-5 desktop graph fixture all redacted. Known R8-S2 residual: terminal-screen copy is fail-open when an X-11 prompt scrolled off; documented test `r7_s4_terminal_screen_copy_is_fail_open_when_the_prompt_scrolled_off` passes. |
| `/gate` rules (clean clone) | PASS except release-only test expectation | `cargo fmt --all -- --check` pass; `cargo clippy --workspace --all-targets -- -D warnings` pass (44.85 s); `xtask deps` pass (48 workspace crates, 330 packages; env/entry/legacy/host-feature/secret ok; strings 1218 literals/243 allowed); `xtask strings` pass; `xtask legacy` pass; `build-ext` pass; `cargo test --workspace --lib` (dev, `ulimit -r 0`) **4030 passed, 0 failed, 22 ignored** across 46 binaries. Release `cargo test --release -p gorca-core --lib` had **1636 passed, 1 failed**, explained below. Full daemon integration suites (`b1_ic`, plugin suites known pre-existing IC-17 abort/manifest failures) were not rerun; see risks. |

### R4 per-surface detail

Runner: `tests/shell/run_shell.sh -- /usr/bin/python3 tests/parity/r4_run.py --out
.../r4/<target> --gorca /tmp/gorca-s17f-target/release/gorca --target <t>`, NVDA desktop preset.
Every target directory keeps `r4.json`, `r4.md`, `run.log`, daemon/app logs. First-speech wall
capture times (not gorca-side): p50 43 ms on every target, p95 47-116 ms, max 123 ms.

- **GTK3** (64 steps, 0 failed, load 3.56, `r4/gtk3`): all object/text/screen/marks/desktop rows
  pass; Entry/Notes Text source `alpha bravo`/`charlie delta`; `review.activate` changes title to
  `Parity gtk 3 Activated`; desktop parent chain reaches `desktop`.
- **GTK4** (64 steps, 0 failed, load 2.93, `r4/gtk4`): BUG-A Text source (`alpha bravo`,
  `charlie delta`, `echo foxtrot`), BUG-B activate (`Parity gtk 4 Activated`), BUG-C Screen
  say-all/abort/read_window, BUG-D desktop root all pass. `review.above`/`below` use the shipped
  NVDA keypad bindings (no harness override).
- **Firefox** (44 steps, 0 failed, load 3.03, `r4/firefox`): Document lines/where, find,
  say-all/abort/read_window, follow toggles, marks, field/textarea Text source, desktop root;
  password canary never spoken; `caret_where` `no location` accepted per ADR-0035 §2.7.
- **Chromium** (44 steps, 0 failed, load 2.38, `r4/chromium`): same coverage; deterministic
  initial Document cursor with Chromium-only auto-read override; password canary never spoken.
- **Shell** (22 steps, 2 failed, load 4.12, `r4/shell`): failures are pre-existing `R4-00 shell:
  hide overview` (eval step speaks nothing, harness-only) and `R4-30 shell: caret_where` ->
  `no location`. Object nav, flat review, say-all (`panel`), read_window, mode cycle, copy_mark,
  desktop root (`gnome-shell, application`) pass.
- **VTE** (21 steps, 3 failed, load 3.03, `r4/vte`): pre-existing failures `R4-19 vte: cur_line`
  (initial cursor at prompt; speaks `no focus / Parity Term, Terminal, terminal / blank`),
  `R4-30 vte: caret_where` -> `no location`, `R4-38 vte: copy_mark` -> `no location` at the empty
  prompt. Say-all (`alpha bravo / charlie delta / echo foxtrot`), abort, read_window, object nav,
  desktop root pass; the `@0.5.0` VTE extension loaded without warning.
- **Qt5** (22 steps, 6 failed, load 2.13, `r4/qt5`): BLOCKED. Window maps and takes focus, but the
  daemon reports `no focus` for the whole run; the 16 "PASS" rows only matched non-empty
  `no focus`/`no action`. `libqt5gui5t64 5.15.15+dfsg-6+deb13u1` links no atspi/dbus/atk and
  ships no Qt accessibility bridge plugin (`r4/blockers.log`). V-Q1 remains unmeasured.
- **Electron**: no binary or package installed (`r4/blockers.log`); only Chromium covers the
  engine family.

### Helper world (real `gorca-helper@gorca` v4 + clipboard + pointer)

`helper-e2e/`: **17 checks, 0 failed** (load 5.66, `powersave`). `review.copy` spoke `copied` and
clipboard readback was 39 B `Name entry edit alpha bravo\nalpha bravo`; text-object copy 7 B
`alpha b`; `to_mark` moved to start mark; route/say_position/left_click/activate/review_to_pointer
and lock toggles pass; secret fixture clipboard 40 B with no canary; logs/speech scan clean.

## Findings and remaining gaps

- **No new product bug found** in S-17 fixes A-G, helper E/F, GAP-1 or R8 graph privacy in the
  accepted paths.
- **Pre-existing VTE/Shell gaps**: VTE `cur_line` initial focus/empty-prompt cursor, VTE
  `caret_where`/`copy_mark` `no location`, Shell `caret_where` `no location`, Shell harness
  `hide overview` step. Unchanged from the S-17 baseline; not new regressions.
- **Qt5 / Electron**: Qt5 has no AT-SPI bridge on the installed Debian package; Electron is not
  installed. Both rows are blocked/unmeasured as reported in S-17 GAP-3.
- **Release-only test expectation failure (pre-existing, test bug)**:
  `crates/gorca-core/src/commands/tests/chooser_prompt.rs:88` expects `"144 items"` in the command
  list. `debug.explain_last` is `Availability::Implemented` only under `cfg!(debug_assertions)`
  and `Planned` in release (`crates/gorca-core/src/commands/table.rs:1263-1266`), so the release
  list has 143 items and the release test fails deterministically (`logs/core-lib-release.log`,
  `logs/chooser-prompt-release-fail.log`). The dev workspace lib run (144 items) passes 4030/4030.
  Fix: branch the expected count on `cfg!(debug_assertions)` (or exclude debug-only commands
  from the release expectation). This does not affect release behavior; the command is inert by
  design in release.
- **R3 review.activate timing note**: the helper harness reports 295.01 ms wall from before the
  Insert-held chord through the app CLICK log; the chord itself sleeps 160 ms and makes five
  D-Bus calls. The R3 `mouse.left_click` row (6.03 ms wall) passes the 50 ms budget; if the owner
  wants `review.activate` under the same wall budget, measure it from the key-down event without
  the chord overhead.
- Other carried scope limits: G1 bench uses a synthetic tree rather than a real mirror/doc
  adapter on the cpu pool (R8-S7); live `gorca debug graph-export` remains fixture-only (S-16
  open design); terminal copy with an X-11 prompt scrolled off is fail-open (R8-S2);
  `b1_ic`/plugin daemon integration suites retain their known pre-existing environment failures
  (IC-17 stall abort, plugin fixture manifest selector) and were not rerun here.

## R9-S3 harness should-fix (post-matrix, uncommitted)

Coordinator asked to stop disabling `browse.say_all_on_load` for every target in
`tests/parity/r4_run.py`. Changed in the working tree (not committed, only that file):

- `Rig` accepts `target` (default `""`); `main()` passes `args.target`.
- The generated `gorca.toml` appends `[browse] say_all_on_load = false` **only when target ==
  `"chromium"`**; all other targets (and the helper rig) keep the shipped default. Comment now
  states the Chromium document-root auto-read reason and that Firefox does not auto-read in the
  same timing.
- Verified after the change in `r9s3/`: **Firefox 44/44 with no `[browse]` section in
  `gorca.toml`** (`r9s3/firefox`, load 1.86); **Chromium 44/44 with the override present**
  (`r9s3/chromium`, load 1.53); quick sanity **helper world 17/17** with no `[browse]` section
  (`r9s3/helper-e2e`, load 1.76). The diff is preserved as `r9s3/r9-s3-r4_run.diff`.
- `tests/parity/README.md:36-38` still says the R4 config sets `say_all_on_load = false`
  generally; it should say Chromium-only. It was not edited here to avoid conflicting with the
  docs owner's in-flight edit.

## Preservation and cleanup

Results directory `docs/reports/2026-12-21-test-engineer-m21-s17-final-results/` (1.1 MB) keeps
all logs, R4 targets (including the blocked qt5 attempt and blockers log), helper runs, graph
JSONL/sweep logs, and R9-S3 reruns; no generated graph key was copied into the repo. Temporary
`/tmp/gorca-s17f-*` source, clones, targets, private work dirs and build logs were removed after
the report was written; the pre-existing `/tmp/gorca-h.UZTgU3` (dated 2026-12-19, not started by
this run) was left untouched. No private session or recorded PID remains from these runs.
