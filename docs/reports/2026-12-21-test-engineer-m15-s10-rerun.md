# M15 S-10 acceptance rerun (elements list, find, virtual selection/clipboard)

Date: 2026-12-19/20. Agent: test-engineer.
Official attempt: `docs/reports/2026-12-21-test-engineer-m15-s10-rerun-results/attempt-20261219-214627-3352043`
Commit snapshot: `git archive d013332b` (HEAD), plus test/harness edits listed below.
Full matrix: `attempt-20261219-214627-3352043/matrix.md`.
Earlier aborted attempt (script edited while running; release build finished, no test run): `attempt-20261219-214045-3329118/ABORTED.txt`.
Candidate-fix and head-repro evidence: `diagnostics/`.

## Environment

- Host: Debian 13, kernel 7.3.4+deb13-amd64, 16 CPUs, Intel Core Ultra 9 285H, governors `powersave` x16.
- Load: start `5.65 7.33 6.07 3/2548`, end `2.78 4.29 5.32 2/2557`; memory pressure start/end `some avg10=0.00`.
- Build: `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `cargo 1.99.1`, `CARGO_BUILD_JOBS=6`, dedicated `/tmp/gorca-te-s10-target.94yX0V` (removed after run).
- Browsers: Mozilla Firefox 153.8.0esr, Chromium 156.0.8078.108; private headless bus via `tests/harness/run-isolated.sh` (dbus-daemon), private Shell via `contrib/gnome-shell-extension/test-rig.sh` on a separate private a11y bus.
- Runner: `tests/chooser/run_s10.sh` (extended), one command, private session only. No live session, bus, grab or live-screen write.

## Harness changes (tests only, not committed)

- `crates/gorca-bench/src/e2e/apps.rs` `FakeMutter::key_text`: sends `unichar=0` on release, real `unichar` on press.
- `crates/gorca-bench/src/e2e/web.rs` `press_unichar` + `Web::press`: computes `unichar` from keysym (Ctrl/Alt => 0, Unicode keysym 0x0100_0000..0x0110_0000 low 24 bits, printable ASCII, Shift+lowercase uppercased). Typing now reaches the find prompt: Firefox and Chromium e2e both echo `c o n s i s t e n c y` and `EL.find`/`EL.find2` PASS.
- `crates/gorca-bench/src/e2e/m8_steps.rs`: removed stale XFAIL on `EL.open`; rewrote EL scenario (`EL.open` elements list + `headings` + `Screen readers learn`, `EL.move`, `EL.activate` via form-fields Tab x3 + Shift+Enter -> focus mode, `EL.find` gorca+Ctrl+F, typed find, `EL.find.go` expects `consistency` + `match 1 of 1`, `EL.find2`, `EL.h`); removed XFAIL on `RD.copy.say` (expects "Alpha"). Remaining XFAILs: `QN.o.2` (P1 `<object>`), `QN.w.1` (P2 spelling); unchanged baseline xfails `FM.tab.real`, `SP.back`.
- New tests: `tests/chooser/s10_find_ch4.rs` (appended to `browse/tests.rs`), `tests/chooser/s10_m15_gates.rs` (CH4/CH5/SM3/SM5 + release-cancel regression), `tests/chooser/s10_shell_rig.rs` (W6/CH5/SM3/SM6 helper boundary). New runners/tools: `tests/chooser/s10_private_shell.sh`, `s10_shell_watch.py`, `s10_mock_helper.py`, `s10_browser_inner.sh`; extended `s10_run_browser.sh`, `s10_inside.sh`, `run_s10.sh`, `summarize_s10.py`.

## Product bug found (for owners)

**Pending cold find is cancelled by the key release of the submitting key** (ADR-0034 §2.5 says a key *press* cancels a pending find).

- At HEAD `d013332b`, `crates/gorca-core/src/commands/keys.rs:20` calls `self.find_cancel_pending()` unconditionally for any key intent including `PressKind::Release`.
- FakeMutter delivers `Enter release` (`pressed=false, keysym=0xff0d, class=Swallowed, kind=Release`) right after the press that starts the async doc find; `find_cancel_pending` drops generation 67 before the worker result returns, so the user hears nothing. Instrumented repro (`diagnostics/head-bug-repro-firefox`) shows `submit_prompt query="consistency"`, `find_start_doc rev=22 cursor_off=190 cached=false listener=true`, then `on_key ... pressed=false ... CANCELLED pending`.
- Regression test: `browse::tests::s10_find_prompt_key_release_must_not_cancel_pending_find` (in `tests/chooser/s10_m15_gates.rs`). Fails on HEAD (`diagnostics/regression-fails-on-head.log`), passes with fix.
- Working-tree fix observed during session (from another agent, uncommitted): guard `if intent.event.pressed && intent.kind != PressKind::Release`. With that fix, all gates pass (`diagnostics/s10-core-gates-with-working-tree-fix.log`, 11 passed/0 failed) and M8-EL passes 7/7 on both browsers (`diagnostics/candidate-fix-firefox-el`, `candidate-fix-chromium-el`).

**X-5 sensitive-app denylist absent** at this commit: `s10_ch4_x5_sensitive_app_denylist_is_absent_at_this_commit` prints `S10|CH4_X5|SKIP|X-5 sensitive-app denylist not present in gorca-config`. Secret-node and X-11 sweeps pass.

## Official attempt results (HEAD snapshot, without product fix)

### Browser e2e (private headless, release)

| Scenario | Browser | Repeats | Pass | Fail | Notes |
|---|---|---|---|---|---|
| M8-EL | Firefox 153.8.0esr | 3 | 6/7 each | 1 (`EL.find.go` P1, silent) | EL.open/move/activate/find/find2/h PASS; typing echoes all chars; EL.find.go fails because of bug above |
| M8-EL | Chromium 156.0.8078.108 | 3 | 6/7 each | 1 (`EL.find.go` P1, silent) | same |
| M8-RD | Firefox 153.8.0esr | 1 | 26/26 | 0 | `RD.copy.say` PASS 2.7 ms; uses mock helper (`s10_mock_helper.py`), see blockers |
| M8-RD | Chromium 156.0.8078.108 | 1 | 26/26 | 0 | `RD.copy.say` PASS 2.6 ms; `M8-RD.key_ms.p99` 1.025 ms |

With the candidate key-release fix (diagnostics, private headless): M8-EL 7/7 Firefox and Chromium; `EL.find.go` 2.0 ms Firefox / 1.7 ms Chromium.

### Core / release gates (fail-before-fix test included)

| Gate | Result | Numbers |
|---|---|---|
| W4 elements list open on 10k nodes (release) | PASS | p50 49.08 µs, p99 59.39 µs (target 15 ms, ceiling 50 ms), `elements::w4_latency` ignored test |
| W5 find on 100k warm index (release) | PASS | cold build 138.21 ms; next p50 915.2 µs p99 1.056 ms; prev p50 902.4 µs p99 1.040 ms |
| CH5 core `info.clipboard` first speech (debug) | PASS | 10k: p50 122 µs p99 161 µs; 4 MiB: p50 56.24 ms p99 58.96 ms; over-4 MiB clean `TooLarge -> clipboard not available`, payload absent from history/last_spoken, logs=0 |
| CH5 core `info.clipboard` (release) | PASS | 10k: p50 7 µs p99 28 µs; 4 MiB: p50 2.47 ms p99 5.17 ms |
| SM-3 virtual selection Shift+End then Ctrl+C at 5 ms | PASS | 200/200 equal to `browse::copy::project`; selected chars 7..18 |
| SM-5 Ctrl+C -> "copied" gorca-side | PASS | gorca-side p50 25 µs p99 30 µs (ceiling 15 ms); key p99 20 µs; done p99 7 µs |
| SM-7 grab predicate | PASS | `commands::compile::sm7_tests` |
| CH4 elements list chooser/filter | PASS | 0 canary in labels, category speech, filter speech, history, logs |
| CH4 copy projection + clipboard write | PASS | copied_chars=61; 0 canary/token/X-11 line in projection, `Set` text, speech, history, logs |
| CH4 clipboard read | PASS | 0 canary in history, viewer, repeat-last, speech.copy_last, tracing, `ClipText` Debug |
| CH4 find flow | PASS | captured_events=52; 0 canary in speech, index, history, find history, logs |
| CH4 find terminal X-11/secret hold | PASS | unsearchable, 0 canary |
| CH4 X-5 sensitive app | SKIP | denylist absent at HEAD |
| S-6 chooser/prompt | PASS | 27/27; K2 prompt submit p99 34 µs, cancel p99 7 µs, chooser close p99 22 µs |
| private-session isolation | PASS | harness `/tmp/gorca-h.wSg11D` |

Other filtered suites all ok: commands-clipboard 8/8, copy-unit 11/11, elements-source 9/9 (1 ignored W4), elements-browse 4/4, browse-copy, browse-ctrl-c, browse-selection-model, browse-selmirror, browse-shift-end, browse-find-secret, browse-find-1..6, find-unit-review 12/12 (1 ignored W5), s6-chooser-prompt 27/27.

### Private Shell helper gates (test-rig GNOME Shell 48, real helper)

| Gate | Result | Numbers |
|---|---|---|
| Helper roundtrip | PASS | `hello gorca я😀`, empty, canary text |
| W6 sink 10k clipboard write | PASS | 40 trials, p50 1.44 ms, p99 21.83 ms, max 21.83 ms (ceiling 50 ms) |
| CH5 helper read | PASS | 10k: 40 trials p50 1.49 ms p99 2.76 ms; 4 MiB: 20 trials p50 58.68 ms p99 67.88 ms (ceiling 250 ms) |
| Over-4 MiB helper | PASS | clean `ClipboardError::TooLarge`, raw D-Bus error has no content, clipboard intact |
| SM-3 sink write/read | PASS | 200/200 exact |
| SM-6 100 copies | PASS | 100 copies at 15 ms spacing, no indicator/prompt |
| SM-6 Shell AT-SPI watch | PASS | mode accessibility_walk (Cache.GetItems UnknownMethod on test-rig Shell); polls=19, baseline_nodes=1383, max_nodes=1383, added_showing=39 (panel/button/label/text items), indicator_or_prompt=0, errors=0 |
| CH4 helper journal/output | PASS | CANARY_IN_SHELL_LOG=0, PAYLOAD_IN_SHELL_LOG=0, CANARY_IN_TEST_OUTPUT=0 |

Runner canary scan over all result logs: 0 files with hits (`canary_in_shell_journal=0`).

## Remaining blockers

1. M8-EL `EL.find.go` fails 3/3 on Firefox and Chromium at HEAD because of the key-release cancellation bug; owner needs to land the fix and the regression test. Not a harness gap anymore: typing works and all other EL steps pass.
2. M8-RD `RD.copy.say` browser e2e runs against `s10_mock_helper.py` (owns `org.gnome.Shell` + `org.gorca.ShellHelper` on the private session bus), because run-isolated has no real Shell helper; real helper was covered separately by the private-Shell rig. Full M8/M8-EL with real Shell helper not combined.
3. X-5 sensitive-app denylist is not implemented at this commit, so CH4 X-5 is skipped rather than passed.
4. Full e2e corpus (non-EL/RD scenarios) was not rerun; only M8-EL and M8-RD were run per brief.
5. Official attempt did not include the working-tree product fix (HEAD snapshot only); candidate-fix numbers are from diagnostic runs in `diagnostics/`.

## Risks / open questions

- All timings taken at `powersave` governor with loadavg 2.8-7.3 and shared host; W4/W5 have large headroom, W6 p99 21.8 ms vs 50 ms ceiling is the tightest and should be rechecked on quiet host.
- SM-6 watcher walks the Shell Accessible tree (1383 nodes) because Cache.GetItems is unavailable; it detects new showing nodes with suspicious roles/names, not pixel-level OSD rendering.
- CH5 helper 4 MiB p99 67.9 ms includes IPC + helper boundary; core-only p99 5.2 ms (release).
- Live user processes (`/usr/local/bin/gorca`, `voicegod`) were left untouched; no test processes or temp targets remain.

## Review follow-up: MF-R2-3 and MF-R2-4 (2026-12-19 late)

Results dir: `docs/reports/2026-12-21-test-engineer-m15-s10-r2-results/`.

### MF-R2-3 — CH5 read-error message after SF-11

`tests/chooser/s10_m15_gates.rs` now expects the real SF-11 message `"clipboard read failed"`
(`ClipError::TooLarge` is not `is_unavailable`; `clipboard.rs:633-638`), and the metric row says
`over_4mib=TooLarge->clipboard_read_failed`. Verified on HEAD `9247eec6` in an isolated
`tools/private-session.sh --no-display` session (snapshot `git archive 9247eec6` + overlay tests):

- `browse::tests::s10_`: **11 passed, 0 failed** (`s10-gates-head-private-session.log`).
- CH5 gate: `S10|CH5|PASS|core_first_speech trials=40 10k_p50_us=126 10k_p99_us=184
  4mib_p50_us=42633 4mib_p99_us=52354 over_4mib=TooLarge->clipboard_read_failed
  no_history_viewer_last_spoken logs=0` (`ch5-head-private-session.log`; standalone run in the
  same private-session setup: 10k p99 262 us, 4 MiB p99 60.35 ms).
- With the uncommitted working tree (which has X-5) CH5 also passes:
  `ch5-working-tree-pass.log` (10k p99 191 us, 4 MiB p99 50.57 ms).

### MF-R2-4 — X-5 probe replaced with a behavioral gate

`tests/chooser/s10_m15_gates.rs`: replaced the source-text probe with
`s10_ch4_x5_sensitive_app_denylist_redacts_speech_and_mirror`. It probes the real config schema at
runtime with `gorca_config::KeyId::of("security", "sensitive_apps")`, so it compiles and prints
`S10|CH4_X5|SKIP|...` on commits without X-5. When the key exists it:

1. parses the documented TOML `[security] sensitive_apps = ["*x5-canary-app*"]` and checks the
   patch and value through `load`/`get_value`;
2. installs those settings into `Core::settings_cell` after the Reader's startup publish;
3. runs a real Core pipeline with a minimal connector that sends `AppLifecycle::Appeared` (the
   testkit `ScriptedConnector` never sends it), focuses a sensitive app node and an ordinary
   control app;
4. asserts the sensitive app snapshot and fused entry are `SECRET`, the focus utterance is passed
   to `PresentationSink` with `secret=true` (speech history/viewer/repeat/copy refusal), and the
   ordinary app speaks normally with `secret=false`.

On HEAD `9247eec6` (X-5 absent) it prints `S10|CH4_X5|SKIP` and the full `s10_` suite is 11/11.

On the current working tree (uncommitted X-5 from rust-engineer: `gorca-config/src/sensitive.rs`,
`settings.rs`, `app_actor.rs`, `model/node.rs`, ...) the behavioral test **fails** and exposes a
product gap: the mirror copy of the focused snapshot becomes sensitive (that assertion passes),
but the snapshot the Reader receives for speech/presentation is still unmarked:

```
X-5 focus utterance must be marked secret for speech history: [("x5-canary-9e7b3c, heading", false)]
```

Root cause: `crates/gorca-core/src/runtime.rs` `do_fetch` sends the raw connector snapshot to the
Reader (`reply(&shared, job, result)`) and only afterwards hands it to the app actor as
`FillMsg::ReaderFetch`, where `app_actor.rs` calls `secret_snapshot`/`secret_batch` for the mirror
and fuse. The Reader's focus snapshot (used by `mark_secret_utt`, speech history, viewer and the
presentation log) never gets the X-5 mark. Fix for owner: mark the fetch result before replying to
the Reader (or mark in `do_fetch` using the app's X-5 state), and keep `s10_ch4_x5_...` as the
regression test. Log: `x5-working-tree-fail.log`.

Note: the X-5 working tree was still changing during this check (`app_actor/tests.rs` updated at
22:19); results above are for the tree at that time. No product files were edited by test-engineer.
