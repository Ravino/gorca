# M15 S-10 acceptance results

Attempt: `<repo>/docs/reports/2026-12-21-test-engineer-m15-s10-results/attempt-20261219-203634-2888318`

## Environment

```text
attempt=attempt-20261219-203634-2888318
date_start=2026-12-19T20:36:34+03:00
repo=<repo>
git_commit=5f8ceb2381464f15fc4f1c29bf30b5ecb2f0a35f
git_branch=main
snapshot=git archive HEAD + tests/chooser/s10_find_ch4.rs appended to browse/tests.rs + crates/gorca-bench/src/e2e/m8_steps.rs (S-10 EL.find update)
cargo_target_dir=/tmp/gorca-te-s10-target.91gCCl (dedicated /tmp temporary, removed after run)
cargo_build_jobs=6
rustc=rustc 1.99.1 (58cf8f9c3 2026-10-13)
cargo=cargo 1.99.1 (5f94df478 2026-08-27)
firefox=Mozilla Firefox 153.8.0esr
chromium=Chromium 156.0.8078.108 built on Debian GNU/Linux 13 (trixie)
host_kernel=7.3.4+deb13-amd64
host_nproc=16
host_governors=powersave,
loadavg_start=4.61 4.52 4.26 3/2596 2888387
pressure_memory_start=some avg10=0.00 avg60=0.00 avg300=0.08 total=622249845
date_end=2026-12-19T20:45:21+03:00
loadavg_end=6.31 6.72 5.67 4/2587 2921107
pressure_memory_end=some avg10=0.09 avg60=1.23 avg300=0.88 total=626939749
status_build=0
status_browser=0
status_tests=0
status_session=0
result_dir=<repo>/docs/reports/2026-12-21-test-engineer-m15-s10-results/attempt-20261219-203634-2888318
```

## Status

```text
browser_firefox_rc=0
browser_chromium_rc=0
private_session_rc=0
canary_log_files_with_hits=0
```

## Metric rows

| Suite | Row | Status | Detail | Log |
|---|---|---|---|---|
| S6 | CH3_idle_release_Chooser | PASS | delay_ms=0 cutoff_ms=300000 alert_at_ms=300100 | s6-chooser-prompt.log |
| S6 | CH3_stall_release_Prompt | PASS | delay_ms=0 cutoff_ms=1000 alert_at_ms=1100 | s6-chooser-prompt.log |
| S6 | CH3_idle_release_Prompt | PASS | delay_ms=0 cutoff_ms=300000 alert_at_ms=300100 | s6-chooser-prompt.log |
| S6 | K2_chooser_close | PASS | p50_us=18 p99_us=38 p99.9_us=47 min_us=18 max_us=47 ceiling_us=5000 target_us=2000 samples=200 ok | s6-chooser-prompt.log |
| S6 | K2_chooser_abort | PASS | p50_us=18 p99_us=27 p99.9_us=28 min_us=18 max_us=28 ceiling_us=5000 target_us=2000 samples=200 ok | s6-chooser-prompt.log |
| S6 | K2_prompt_cancel | PASS | p50_us=3 p99_us=8 p99.9_us=8 min_us=2 max_us=8 ceiling_us=5000 target_us=2000 samples=100 | s6-chooser-prompt.log |
| S6 | K2_prompt_submit | PASS | p50_us=7 p99_us=40 p99.9_us=40 min_us=7 max_us=40 ceiling_us=5000 target_us=2000 samples=100 | s6-chooser-prompt.log |
| S6 | CH4_SPEECH_HISTORY_EXCLUSION | PASS | sensitive placeholder and typing echo absent from chooser; placeholder only in history review | s6-chooser-prompt.log |

## W5 release output

```text
W5 warm find next: p50 921.132µs p99 1.05303ms; prev: p50 912.766µs p99 1.044647ms
```

## e2e M8-EL: firefox

Source: `e2e-firefox/20261219T174050Z-steps.md`

| step | P | status | ms | what | wanted | heard / reason |
|---|---|---|---|---|---|---|
| EL.open | P0 | XFAIL | - | gorca+F7: the elements list opens | elements list | (silent) browse.elements_list is Planned(M7): not implemented on main |
| EL.find | P1 | PASS | 0.2 | gorca+Ctrl+F: find in page | find |  |
| EL.h | P1 | PASS | 0.8 | H still works after the dialogs | heading |  |

## e2e M8-EL: chromium

Source: `e2e-chromium/20261219T174116Z-steps.md`

| step | P | status | ms | what | wanted | heard / reason |
|---|---|---|---|---|---|---|
| EL.open | P0 | XFAIL | - | gorca+F7: the elements list opens | elements list | (silent) browse.elements_list is Planned(M7): not implemented on main |
| EL.find | P1 | PASS | 0.5 | gorca+Ctrl+F: find in page | find |  |
| EL.h | P1 | PASS | 0.8 | H still works after the dialogs | heading |  |

